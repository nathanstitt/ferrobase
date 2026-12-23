import { type BrowserContext, expect, type Page, test } from '@playwright/test'
import type {} from '../../client/tests/browser/contract-entry'
import { chromiumWithCache, MadeForTest } from './made-for-test'
import { type StoragePage, startStoragePage } from './serve'

// The IndexedDB adapter of the queue over several pages (tabs) of one origin (plan Task 9): owners by Web Locks, the
// adoption of the entries of a page that closed or crashed, the purge of another user's store, the formats, the quota,
// the memory mode, and the order over tabs (spec decision 33). Each wait is a `page.evaluate` of a promise that
// resolves at an event of the page. A wait for a page that closed is the grant of a lock request for that page's lock
// (`waitFree`), not a poll.

let server: StoragePage

test.beforeAll(async () => {
    server = await startStoragePage('client/tests/browser/contract-entry.ts')
})

test.afterAll(async () => {
    await server.close()
})

const USER = 'alice'
const BOB = 'bob'
/** A quota override far above what the tests store. */
const LARGE_QUOTA = 1024 * 1024 * 1024

/** A server text of this test (and of its browser: the test id differs for each project). */
function serverOf(): string {
    return `https://${test.info().testId}.test`
}

const scopeLock = (server: string, user: string) => `ferrobase-queue:${server}:${user}`
const ownerLock = (server: string, user: string, owner: string) => `${scopeLock(server, user)}:${owner}`

async function openPage(context: BrowserContext, path: '/' | '/other' = '/'): Promise<Page> {
    const page = await context.newPage()
    await page.goto(`${server.url}${path}`)
    return page
}

const openStore = (page: Page, server: string, owner: string, user = USER, format?: number) =>
    page.evaluate(([s, u, o, f]) => ferrobaseQueue.openStore(s, u, o, f ?? undefined), [server, user, owner, format ?? null] as const)
const loadStore = (page: Page) => page.evaluate(() => ferrobaseQueue.loadStore())
const addEntry = (page: Page, key: string) => page.evaluate((k) => ferrobaseQueue.addEntry(k), key)
const adopted = (page: Page) => page.evaluate(() => ferrobaseQueue.adopted())
const adoptedSoFar = (page: Page) => page.evaluate(() => ferrobaseQueue.adoptedSoFar())
const settleEntry = (page: Page, n: number) => page.evaluate((each) => ferrobaseQueue.settleEntry(each), n)
const settleKey = (page: Page, key: string) => page.evaluate((k) => ferrobaseQueue.settleKey(k), key)
const clearOlderOf = (page: Page, n: number) => page.evaluate((each) => ferrobaseQueue.clearOlderOf(each), n)
const closeStore = (page: Page) => page.evaluate(() => ferrobaseQueue.closeStore())
const databaseNames = (page: Page) => page.evaluate(() => ferrobaseQueue.databaseNames())
const waitFree = (page: Page, name: string) => page.evaluate((lock) => ferrobaseQueue.waitFree(lock), name)

/** A promise of the page and a flag that tells whether it has settled; for the checks that a call still waits. */
function track<T>(promise: Promise<T>): { promise: Promise<T>; settled: () => boolean } {
    let settled = false
    promise.then(
        () => {
            settled = true
        },
        () => {
            settled = true
        }
    )
    return { promise, settled: () => settled }
}

/** Waits until the scope lock and the owner lock of `owner` are free, as seen from `page`: the owner's page has gone. */
async function untilGone(page: Page, server: string, owner: string, user = USER): Promise<void> {
    expect(await waitFree(page, ownerLock(server, user, owner))).toBe('free')
    expect(await waitFree(page, scopeLock(server, user))).toBe('free')
}

test('a page that closes gives its entries to the page that is open', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    const b = await openPage(context, '/other')
    await openStore(a, s, 'a')
    await openStore(b, s, 'b')
    await addEntry(a, 'k1')
    await addEntry(a, 'k2')
    const taken = adopted(b)
    await closeStore(a)
    expect(await taken).toEqual(['k1', 'k2'])
    const c = await openPage(context)
    await openStore(c, s, 'c')
    expect((await loadStore(c)).keys).toEqual([])
})

// The subject of this test needs page A and page B in separate renderer processes: B lives on after the process of A
// ends. Flashwright's default isolation 'recycled' starts Chromium with --renderer-process-limit=1, so the two tabs share
// one process and the crash of A ends B too. The tag puts the test in the project `chromium-own-renderer` of
// playwright.storage.config.ts, which uses 'strict': the process model of a real browser.
test('a page that crashes gives its entries to the page that is open', { tag: '@own-renderer' }, async ({ browserName, context }) => {
    test.skip(browserName !== 'chromium', 'chrome://crash ends a page only in Chromium')
    const s = serverOf()
    const a = await openPage(context)
    const b = await openPage(context, '/other')
    await openStore(a, s, 'a')
    await openStore(b, s, 'b')
    await addEntry(a, 'k1')
    const taken = adopted(b)
    const crashed = a.waitForEvent('crash')
    expect(await a.goto('chrome://crash').then(() => 'navigated', () => 'failed')).toBe('failed')
    await crashed
    expect(await taken).toEqual(['k1'])
})

test('a page that starts gets the entries of a page that closed before', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    await openStore(a, s, 'a')
    await addEntry(a, 'k1')
    await addEntry(a, 'k2')
    await a.close()
    const b = await openPage(context)
    await untilGone(b, s, 'a')
    await openStore(b, s, 'b')
    expect(await loadStore(b)).toEqual({ keys: ['k1', 'k2'], owners: ['b', 'b'] })
    expect(await adoptedSoFar(b)).toEqual([])
})

test('two pages that start at the same time: the entries of a dead owner come to one of them, one time', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    await openStore(a, s, 'a')
    for (const key of ['k1', 'k2', 'k3']) await addEntry(a, key)
    await a.close()
    const b = await openPage(context)
    const c = await openPage(context, '/other')
    await untilGone(b, s, 'a')
    const [fromB, fromC] = await Promise.all(
        ([
            [b, 'b'],
            [c, 'c'],
        ] as const).map(async ([page, owner]) => {
            await openStore(page, s, owner)
            return (await loadStore(page)).keys
        })
    )
    const all = [...(fromB ?? []), ...(fromC ?? [])]
    expect(all.sort()).toEqual(['k1', 'k2', 'k3'])
})

test('a new page learns of a living owner with no entry, and adopts when that owner adds and closes', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    const b = await openPage(context, '/other')
    await openStore(a, s, 'a')
    await openStore(b, s, 'b')
    await addEntry(a, 'k1')
    const taken = adopted(b)
    await closeStore(a)
    expect(await taken).toEqual(['k1'])
})

test('an open for another user deletes the closed store of the first user and gives queue_purged with the count', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    await openStore(a, s, 'a')
    await addEntry(a, 'k1')
    await addEntry(a, 'k2')
    await closeStore(a)
    const b = await openPage(context)
    await untilGone(b, s, 'a')
    expect(await databaseNames(b)).toContain(`ferrobase-queue-v1:${s}:${USER}`)
    expect(await openStore(b, s, 'b', BOB)).toEqual({ mode: 'persistent', notices: [{ code: 'queue_purged', entries: 2 }] })
    expect(await databaseNames(b)).not.toContain(`ferrobase-queue-v1:${s}:${USER}`)
})

test('it does not delete the store of a page that is open', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    await openStore(a, s, 'a')
    await addEntry(a, 'k1')
    const b = await openPage(context)
    expect(await openStore(b, s, 'b', BOB)).toEqual({ mode: 'persistent', notices: [] })
    expect(await databaseNames(b)).toContain(`ferrobase-queue-v1:${s}:${USER}`)
    expect((await loadStore(a)).keys).toEqual(['k1'])
})

test('destroy removes the database of the scope', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    await openStore(a, s, 'a')
    await addEntry(a, 'k1')
    expect(await databaseNames(a)).toContain(`ferrobase-queue-v1:${s}:${USER}`)
    await a.evaluate(() => ferrobaseQueue.destroyStore())
    expect(await databaseNames(a)).not.toContain(`ferrobase-queue-v1:${s}:${USER}`)
})

test('destroy in one page closes the store of the scope in another page: its calls reject with the closed error', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    const b = await openPage(context, '/other')
    await openStore(a, s, 'a')
    await openStore(b, s, 'b')
    await addEntry(a, 'k1')
    expect(await b.evaluate(() => ferrobaseQueue.tryAdd('k2', 10))).toEqual({ ok: true, error: '', message: '' })
    await a.evaluate(() => ferrobaseQueue.destroyStore())
    expect(await b.evaluate(() => ferrobaseQueue.tryAdd('k3', 10))).toEqual({ ok: false, error: 'Error', message: 'the queue store is closed' })
    const c = await openPage(context)
    await openStore(c, s, 'c')
    expect((await loadStore(c)).keys).toEqual([])
})

test('a store of another format is deleted and gives queue_format with the count', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    await openStore(a, s, 'a', USER, 0)
    await addEntry(a, 'k1')
    await addEntry(a, 'k2')
    await a.close()
    const b = await openPage(context)
    await untilGone(b, s, 'a')
    expect(await openStore(b, s, 'b')).toEqual({ mode: 'persistent', notices: [{ code: 'queue_format', entries: 2 }] })
    expect((await databaseNames(b)).filter((name) => name.startsWith('ferrobase-queue-v0:'))).toEqual([])
})

test('a quota error on add rejects the add and keeps the entries that are stored', async ({ browserName, context }) => {
    test.skip(browserName !== 'chromium', 'only Chromium has a quota override (Storage.overrideQuotaForOrigin)')
    const s = serverOf()
    const a = await openPage(context)
    const cdp = await context.newCDPSession(a)
    // Entries of 48 KiB, below the size at which Chromium writes a value of IndexedDB as a separate blob (64 KiB): with
    // entries of 128 KiB and 512 KiB the first add was refused at once, under a quota of 2 MiB and of 5 MiB.
    await cdp.send('Storage.overrideQuotaForOrigin', { origin: server.url, quotaSize: 1_048_576 })
    await openStore(a, s, 'a')
    const stored: string[] = []
    let refused: { key: string; error: string } | null = null
    for (let index = 0; index < 64 && refused === null; index++) {
        const key = `k${index}`
        const outcome = await a.evaluate(([k, bytes]) => ferrobaseQueue.tryAdd(k, bytes), [key, 48 * 1024] as const)
        if (outcome.ok) stored.push(key)
        else refused = { key, error: outcome.error }
    }
    expect(refused, 'an add was refused under the quota').not.toBeNull()
    expect(stored.length, `the first add was refused: ${JSON.stringify(refused)}`).toBeGreaterThan(0)
    expect(refused?.error).toBe('QuotaExceededError')
    expect((await loadStore(a)).keys).toEqual(stored)
})

// Above 64 KiB, Chromium writes a value of IndexedDB as a separate blob. Firefox and WebKit have no quota override in
// Playwright (CDP's Storage.overrideQuotaForOrigin is Chromium's), so they cannot run this test.
test('an entry above 64 KiB is stored under a quota that allows it, and refused with QuotaExceededError under one that does not', async ({
    browserName,
    context,
}) => {
    test.skip(browserName !== 'chromium', 'only Chromium has a quota override (Storage.overrideQuotaForOrigin)')
    const s = serverOf()
    const a = await openPage(context)
    const cdp = await context.newCDPSession(a)
    await openStore(a, s, 'a')
    // First the small quota: Chromium did not apply a quota lowered after a large one to the next add (seen in this task).
    await cdp.send('Storage.overrideQuotaForOrigin', { origin: server.url, quotaSize: 64 * 1024 })
    const refused = await a.evaluate(([k, bytes]) => ferrobaseQueue.tryAdd(k, bytes), ['big1', 128 * 1024] as const)
    expect(refused.error).toBe('QuotaExceededError')
    await cdp.send('Storage.overrideQuotaForOrigin', { origin: server.url, quotaSize: LARGE_QUOTA })
    expect(await a.evaluate(([k, bytes]) => ferrobaseQueue.tryAdd(k, bytes), ['big2', 128 * 1024] as const)).toEqual({ ok: true, error: '', message: '' })
    expect((await loadStore(a)).keys).toEqual(['big2'])
})

test('with no navigator.locks the store is in memory mode with the notice queue_unavailable', async ({ context }) => {
    const page = await context.newPage()
    await page.addInitScript(() => {
        Reflect.deleteProperty(Navigator.prototype, 'locks')
    })
    await page.goto(`${server.url}/`)
    expect(await page.evaluate(() => 'locks' in navigator)).toBe(false)
    expect(await openStore(page, serverOf(), 'a')).toEqual({ mode: 'memory', notices: [{ code: 'queue_unavailable', entries: 0 }] })
    expect(await addEntry(page, 'k1')).toBeGreaterThan(0)
})

test('clearOlder waits for the older entry of a living page and resolves when that page settles it', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    const b = await openPage(context, '/other')
    await openStore(a, s, 'a')
    await openStore(b, s, 'b')
    const n1 = await addEntry(a, 'k1')
    const n2 = await addEntry(b, 'k2')
    const waiting = track(clearOlderOf(b, n2))
    await addEntry(a, 'k3')
    expect(waiting.settled(), 'clearOlder of B resolved while A holds an older entry').toBe(false)
    await settleEntry(a, n1)
    expect(await waiting.promise).toEqual([])
})

test('the deadlock input of the group review over three pages: a dead page, two living pages, and both go on', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    await openStore(a, s, 'a')
    await addEntry(a, 'k1')
    await a.close()
    const c = await openPage(context)
    await untilGone(c, s, 'a')
    await openStore(c, s, 'c')
    const n2 = await addEntry(c, 'k2')
    const b = await openPage(context, '/other')
    await openStore(b, s, 'b')
    const n3 = await addEntry(b, 'k3')
    const forB = track(clearOlderOf(b, n3))
    expect(await b.evaluate(() => ferrobaseQueue.untilClearOlderAdopted(1))).toEqual(['k1'])
    expect(forB.settled(), 'B resolved while k2 of living C is older than k3').toBe(false)
    const forC = track(clearOlderOf(c, n2))
    await settleKey(b, 'k1')
    expect(await forC.promise).toEqual([])
    await settleKey(c, 'k2')
    expect(await forB.promise).toEqual(['k1'])
})

test('a request of clearOlder takes the place of the request for that owner, and none is left over', async ({ context }) => {
    const s = serverOf()
    const a = await openPage(context)
    const b = await openPage(context, '/other')
    await openStore(a, s, 'a')
    await openStore(b, s, 'b')
    const lock = ownerLock(s, USER, 'a')
    const pending = () => b.evaluate((name) => ferrobaseQueue.pendingCount(name), lock)
    // B's open queued one request for A's lock (B watches A).
    expect(await pending(), 'the request of B for the lock of living A').toBe(1)
    const n1 = await addEntry(a, 'k1')
    const n2 = await addEntry(b, 'k2')
    const waiting = track(clearOlderOf(b, n2))
    await addEntry(a, 'k3')
    expect(waiting.settled(), 'clearOlder of B resolved while A holds an older entry').toBe(false)
    // The NEW request of clearOlder aborted the one before: one request, not two.
    expect(await pending(), 'one request for the lock of A while clearOlder waits').toBe(1)
    await settleEntry(a, n1)
    expect(await waiting.promise).toEqual([])
    expect(await pending(), 'one request for the lock of A after clearOlder resolved').toBe(1)
    // The request that is left is B's watch of A: it is granted when A goes, and B adopts A's entry.
    const taken = adopted(b)
    await closeStore(a)
    expect(await taken).toEqual(['k3'])
})

// The renewal of a lock request for an owner whose page went into the back/forward cache (`hidden` with `persisted`):
// the tests post that message themselves (as the owner's page does at `pagehide`), so they run in every engine, and
// the time of the renewals is Playwright's fake clock. Each stop path ends the renewals: the page came back (`shown`),
// no call waits for that owner, the store closed, and the owner no longer holds an entry older than the call.
test.describe('the renewal of a request for the lock of an owner in the back/forward cache', () => {
    const requestCount = (page: Page, name: string) => page.evaluate((lock) => ferrobaseQueue.requestCount(lock), name)
    const untilRequests = (page: Page, name: string, count: number) => page.evaluate(([lock, n]) => ferrobaseQueue.untilRequests(lock, n), [name, count] as const)
    const tell = (page: Page, server: string, type: 'hidden' | 'shown', owner: string) =>
        page.evaluate(([s, t, o]) => ferrobaseQueue.tellOwner(s, 'alice', t, o), [server, type, owner] as const)
    const pendingCount = (page: Page, name: string) => page.evaluate((lock) => ferrobaseQueue.pendingCount(lock), name)

    /**
     * Fake timers that fire only at `runFor`. With `install` alone the fake time goes on with the real time: under load
     * the renewal after 100 ms came before the test read the count (4 requests, not 3).
     */
    async function stoppedClock(context: BrowserContext): Promise<void> {
        await context.clock.install({ time: 0 })
        await context.clock.pauseAt(1_000)
    }

    /** Page B waits in `clearOlder` for the older entry of living page A, and A's page went into the cache (B renews). */
    async function renewing(context: BrowserContext) {
        await stoppedClock(context)
        const s = serverOf()
        const a = await openPage(context)
        const b = await openPage(context, '/other')
        await openStore(a, s, 'a')
        await openStore(b, s, 'b')
        const n1 = await addEntry(a, 'k1')
        const n2 = await addEntry(b, 'k2')
        const lock = ownerLock(s, USER, 'a')
        const waiting = track(clearOlderOf(b, n2))
        // B's watch of A at its open, and the NEW request of the call.
        await untilRequests(b, lock, 2)
        await tell(b, s, 'hidden', 'a')
        const first = await requestCount(b, lock)
        expect(first, 'the renewal at the hidden message').toBe(3)
        return { s, a, b, n1, lock, waiting }
    }

    test('many renewals leave one open request for the lock of the owner', async ({ context }) => {
        const { b, lock, waiting } = await renewing(context)
        await context.clock.runFor(60_000)
        expect(await requestCount(b, lock), 'renewals after 100, 500, 2000 ms, then every 5 s').toBeGreaterThanOrEqual(13)
        expect(await pendingCount(b, lock)).toBe(1)
        expect(waiting.settled()).toBe(false)
    })

    test('the renewals end when the page of the owner came back', async ({ context }) => {
        const { s, b, lock, waiting } = await renewing(context)
        await context.clock.runFor(1_000)
        await tell(b, s, 'shown', 'a')
        const stopped = await requestCount(b, lock)
        await context.clock.runFor(60_000)
        expect(await requestCount(b, lock)).toBe(stopped)
        expect(waiting.settled()).toBe(false)
    })

    test('the renewals end when no call waits for the owner', async ({ context }) => {
        const { a, b, n1, lock, waiting } = await renewing(context)
        await settleEntry(a, n1)
        expect(await waiting.promise).toEqual([])
        const stopped = await requestCount(b, lock)
        await context.clock.runFor(60_000)
        expect(await requestCount(b, lock)).toBe(stopped)
    })

    test('the renewals end when the store closes', async ({ context }) => {
        const { b, lock, waiting } = await renewing(context)
        await closeStore(b)
        await waiting.promise.catch(() => undefined)
        const stopped = await requestCount(b, lock)
        await context.clock.runFor(60_000)
        expect(await requestCount(b, lock)).toBe(stopped)
    })

    // The tests count the requests that the store makes. WebKit collects the JS object of `navigator.locks` when no
    // script holds it (at a garbage collection, which a test cannot start), and the next `navigator.locks` is a new
    // object without the properties of the old one: a count kept on the old object stopped, and a wait for a count
    // never ended (CI on macOS, at `untilRequests` of the test below). Here each read of `navigator.locks` gives a new
    // object, as after each collection, and the page opens a store.
    test('the count of the lock requests of a page goes on when navigator.locks gives a new object', async ({ context }) => {
        const page = await context.newPage()
        await page.addInitScript(() => {
            const getter = Object.getOwnPropertyDescriptor(Navigator.prototype, 'locks')?.get
            if (getter === undefined) throw new Error('Navigator.prototype has no getter of locks')
            Object.defineProperty(Navigator.prototype, 'locks', {
                configurable: true,
                get(this: Navigator) {
                    const manager: LockManager = Reflect.apply(getter, this, [])
                    const own = new Map<string | symbol, unknown>()
                    return new Proxy(manager, {
                        get(target, key) {
                            if (own.has(key)) return own.get(key)
                            const value: unknown = Reflect.get(target, key, target)
                            return typeof value === 'function' ? value.bind(target) : value
                        },
                        defineProperty(_target, key, descriptor) {
                            own.set(key, descriptor.value)
                            return true
                        },
                    })
                },
            })
        })
        await page.goto(`${server.url}/`)
        expect(await page.evaluate(() => navigator.locks === navigator.locks), 'each read gives a new object').toBe(false)
        const s = serverOf()
        await openStore(page, s, 'a')
        expect(await requestCount(page, ownerLock(s, USER, 'a'))).toBe(1)
    })

    test('the renewals for an owner end when it holds no entry older than the call any more, while the call waits for another owner', async ({ context }) => {
        await stoppedClock(context)
        const s = serverOf()
        const a = await openPage(context)
        const c = await openPage(context)
        const b = await openPage(context, '/other')
        await openStore(a, s, 'a')
        await openStore(c, s, 'c')
        await openStore(b, s, 'b')
        const n1 = await addEntry(a, 'k1')
        await addEntry(c, 'k2')
        const n3 = await addEntry(b, 'k3')
        const lock = ownerLock(s, USER, 'a')
        const waiting = track(clearOlderOf(b, n3))
        await untilRequests(b, lock, 2)
        await tell(b, s, 'hidden', 'a')
        expect(await requestCount(b, lock)).toBe(3)
        // A settles its entry; B checks again (at the `settled` message) and waits only for C.
        await b.evaluate(([server, owner]) => ferrobaseQueue.listenOwnerMessage(server, 'alice', 'settled', owner), [s, 'a'] as const)
        await settleEntry(a, n1)
        await b.evaluate(() => ferrobaseQueue.heardOwnerMessage())
        // A write transaction of B starts after the read of that check (an overlapping write waits for it).
        await addEntry(b, 'k4')
        const stopped = await requestCount(b, lock)
        await tell(b, s, 'hidden', 'a')
        await context.clock.runFor(60_000)
        expect(await requestCount(b, lock)).toBe(stopped)
        expect(waiting.settled(), 'B still waits for the older entry of C').toBe(false)
    })
})

test('the afterEach of a test whose beforeEach failed closes nothing that the test before made', async ({ browserName }) => {
    test.skip(browserName !== 'chromium', 'it uses no browser: one project runs it')
    const closed: string[] = []
    const made = new MadeForTest<string>()
    await made.make(async () => ({ value: 'first', close: async () => void closed.push('first') }))
    expect(made.value).toBe('first')
    await made.close()
    await expect(made.make(() => Promise.reject(new Error('the launch failed')))).rejects.toThrow('the launch failed')
    await made.close()
    expect(closed).toEqual(['first'])
    expect(() => made.value).toThrow('the beforeEach of this test made nothing')
})

test.describe('with the back/forward cache of Chromium on', () => {
    // As in locks.spec.ts: the full Chromium without --disable-back-forward-cache; it is ended with kill() (its graceful
    // close on macOS can take longer than the test).
    test.skip(({ browserName }) => browserName !== 'chromium', 'only Chromium has a switch of Playwright that turns its back/forward cache off')

    const made = new MadeForTest<BrowserContext>()
    let context: BrowserContext
    test.beforeEach(async ({ playwright }) => {
        await made.make(() => chromiumWithCache(playwright.chromium))
        context = made.value
    })
    test.afterEach(() => made.close())

    test('a clearOlder that waits for a living page ends when that page goes into the back/forward cache: the page tells at pagehide, and the waiting store asks again', async () => {
        const s = serverOf()
        const a = await openPage(context)
        const b = await openPage(context, '/other')
        await openStore(a, s, 'a')
        await openStore(b, s, 'b')
        await addEntry(a, 'k1')
        const n2 = await addEntry(b, 'k2')
        // The call's NEW request for A's lock is queued while A lives: Chromium never grants it once A is in the cache.
        const waiting = track(clearOlderOf(b, n2))
        await addEntry(a, 'k3')
        expect(waiting.settled(), 'clearOlder of B resolved while A holds an older entry').toBe(false)
        expect(await b.evaluate((name) => ferrobaseQueue.pendingCount(name), ownerLock(s, USER, 'a'))).toBe(1)
        await a.goto(`${server.url}/other`)
        expect(await waiting.promise).toEqual(['k1'])
        expect(await loadStore(b)).toEqual({ keys: ['k1', 'k2', 'k3'], owners: ['b', 'b', 'b'] })
    })

    test('the order over tabs: a page in the back/forward cache with an older entry; the page that writes later adopts it and gets it first', async () => {
        const s = serverOf()
        const a = await openPage(context)
        const b = await openPage(context, '/other')
        const reasons: string[] = []
        const cdp = await context.newCDPSession(a)
        cdp.on('Page.backForwardCacheNotUsed', (event) => reasons.push(...event.notRestoredExplanations.map((each) => each.reason)))
        await cdp.send('Page.enable')
        // A is a page of the queue: a WebSocket, an IndexedDB connection and a channel stay open while it lives.
        for (const resource of ['websocket', 'indexeddb', 'broadcastchannel'] as const) {
            expect(await a.evaluate(([kind, name]) => ferrobaseQueue.keepOpen(kind, name), [resource, `${test.info().testId}-kept`] as const)).toBe('open')
        }
        // B is open before A leaves: its request for A's lock is queued before A goes into the cache (facts S3.3b).
        await openStore(a, s, 'a')
        await openStore(b, s, 'b')
        await addEntry(a, 'k1')
        const before = (await a.evaluate(() => ferrobaseQueue.documentState())).id
        await a.goto(`${server.url}/other`)
        const other = (await a.evaluate(() => ferrobaseQueue.documentState())).id
        const n2 = await addEntry(b, 'k2')
        // Positive control: the request that B queued before does not get A's lock while A is in the cache.
        expect(await adoptedSoFar(b)).toEqual([])
        expect(await clearOlderOf(b, n2)).toEqual(['k1'])
        expect(await loadStore(b)).toEqual({ keys: ['k1', 'k2'], owners: ['b', 'b'] })
        const shown = a.waitForEvent('console', (message) => {
            const [word, , id] = message.text().split(' ')
            return word === 'pageshow' && id !== other
        })
        await a.goBack({ waitUntil: 'commit' })
        await shown
        expect({ sameDocument: (await a.evaluate(() => ferrobaseQueue.documentState())).id === before, reasons }).toEqual({
            sameDocument: false,
            reasons: ['WebLocksContention'],
        })
    })
})
