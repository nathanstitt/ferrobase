import { readdirSync, readFileSync } from 'node:fs'
import { type BrowserContext, expect, type Page, test } from '@playwright/test'
import { chromiumWithCache, MadeForTest } from './made-for-test'
import { type StoragePage, startStoragePage } from './serve'

// Spike S3 of the sync 2c plan (docs/plans/2026-12-07-sync-2c-offline.md, Task 3): the facts of Web Locks and
// BroadcastChannel between pages that the queue's rule for several tabs depends on, in Chromium, Firefox and WebKit.
// The answers are in docs/plans/2026-12-07-sync-2c-offline-facts.md. Each wait is a `page.evaluate` of a promise that
// resolves at an event of the page (a lock granted, a message received). A wait that does not end fails at the test
// time-out; the error names the `page.evaluate` that did not resolve, with the line of the test that started it.

type StorageFacts = typeof import('../../client/tests/browser/storage-facts-entry')

declare global {
    var ferrobaseTest: StorageFacts
}

let server: StoragePage

test.beforeAll(async () => {
    server = await startStoragePage('client/tests/browser/storage-facts-entry.ts')
})

test.afterAll(async () => {
    await server.close()
})

/** A lock or channel name of this test (and of its browser: the test id differs for each project). */
function nameOf(suffix = ''): string {
    return `${test.info().testId}${suffix}`
}

async function openPage(context: BrowserContext, path: '/' | '/other'): Promise<Page> {
    const page = await context.newPage()
    await page.goto(`${server.url}${path}`)
    return page
}

const hold = (page: Page, name: string) => page.evaluate((lock) => ferrobaseTest.hold(lock), name)
const holdShared = (page: Page, name: string) => page.evaluate((lock) => ferrobaseTest.holdShared(lock), name)
const tryLock = (page: Page, name: string) => page.evaluate((lock) => ferrobaseTest.tryLock(lock), name)
const waitLock = (page: Page, name: string) => page.evaluate((lock) => ferrobaseTest.waitLock(lock), name)
const heldLocks = (page: Page) => page.evaluate(() => ferrobaseTest.heldLocks())
const heldHere = (page: Page) => page.evaluate(() => ferrobaseTest.heldHere())
const documentState = (page: Page) => page.evaluate(() => ferrobaseTest.documentState())
const listen = (page: Page, channel: string) => page.evaluate((name) => ferrobaseTest.listen(name), channel)
const heard = (page: Page, channel: string, count: number) =>
    page.evaluate(([name, n]) => ferrobaseTest.heard(name, n), [channel, count] as const)
const ready = (page: Page, channel: string, peers: number) =>
    page.evaluate(([name, n]) => ferrobaseTest.ready(name, n), [channel, peers] as const)
const say = (page: Page, channel: string, text: string) =>
    page.evaluate(([name, message]) => ferrobaseTest.say(name, message), [channel, text] as const)

/** A promise of the page and a flag that tells whether it has settled; for the checks that a request still waits. */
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

/**
 * Starts a queued request of page B for the lock that page A holds, and proves that it waits: a later `ifAvailable`
 * request of B (which the lock manager takes after the queued one) is refused, and the queued one has not resolved.
 * The grant is in an object: an async function that returned the promise itself would wait for it.
 */
async function waitBehind(b: Page, name: string): Promise<{ granted: Promise<'granted'>; settled: () => boolean }> {
    const waiting = track(waitLock(b, name))
    expect(await tryLock(b, name), 'tryLock in B while A holds the lock').toBe(false)
    expect(waiting.settled(), 'the queued request of B resolved while A holds the lock').toBe(false)
    return { granted: waiting.promise, settled: waiting.settled }
}

test('a lock of a page that closed goes to the page that waits', async ({ context }) => {
    const name = nameOf()
    const a = await openPage(context, '/')
    const b = await openPage(context, '/other')
    expect(await hold(a, name)).toBe('held')
    const waiting = await waitBehind(b, name)
    await a.close()
    await test.step('B gets the lock after A closed', async () => {
        expect(await waiting.granted).toBe('granted')
    })
})

const MIB = 1_048_576

/** The processes under this test worker (the browser that it started, and that browser's children), from /proc. */
function processesOfThisWorker(): { pid: number; rssKib: number; command: string }[] {
    const all = readdirSync('/proc').flatMap((entry) => {
        if (!/^\d+$/.test(entry)) return []
        try {
            const stat = readFileSync(`/proc/${entry}/stat`, 'utf8')
            const parent = Number(stat.slice(stat.lastIndexOf(')') + 2).split(' ')[1])
            const rssKib = Number(/VmRSS:\s+(\d+)/.exec(readFileSync(`/proc/${entry}/status`, 'utf8'))?.[1] ?? 0)
            const command = readFileSync(`/proc/${entry}/cmdline`, 'utf8').split('\0')[0] ?? ''
            return [{ pid: Number(entry), parent, rssKib, command }]
        } catch {
            // The process ended while the list was read.
            return []
        }
    })
    const ours = new Set([process.pid])
    for (let grew = true; grew; ) {
        grew = false
        for (const each of all) {
            if (!ours.has(each.pid) && ours.has(each.parent)) {
                ours.add(each.pid)
                grew = true
            }
        }
    }
    return all.filter((each) => each.pid !== process.pid && ours.has(each.pid))
}

/**
 * Ends the web process of a WebKit page with SIGKILL. Playwright has no call that crashes a WebKit page, so the page
 * marks its process with 400 MiB of memory; the test kills the WPEWebProcess of this worker's browser with the most
 * memory, and first proves that the mark makes that process unique (300 MiB above the next one).
 */
async function killWebKitPage(page: Page): Promise<void> {
    await page.evaluate((bytes) => ferrobaseTest.ballast(bytes), 400 * MIB)
    const web = processesOfThisWorker()
        .filter((each) => each.command.endsWith('WebProcess'))
        .sort((x, y) => y.rssKib - x.rssKib)
    const [marked, next] = web
    if (marked === undefined) throw new Error('no WPEWebProcess under this worker')
    expect(marked.rssKib - (next?.rssKib ?? 0), 'the marked web process has 300 MiB more than the next one').toBeGreaterThan(
        (300 * MIB) / 1024
    )
    process.kill(marked.pid, 'SIGKILL')
}

/** Ends the process of page A in the way that each engine permits; see the facts file, row S3.2. */
async function crashPage(browserName: string, page: Page): Promise<void> {
    if (browserName === 'webkit') return killWebKitPage(page)
    // chrome://crash (Chromium) and about:crashcontent (Firefox) are debug URLs that the current content process of the
    // page handles: they end that process. The navigation itself fails, because the page is gone.
    const url = browserName === 'chromium' ? 'chrome://crash' : 'about:crashcontent'
    const navigation = await page.goto(url).then(
        () => 'navigated',
        () => 'failed'
    )
    expect(navigation).toBe('failed')
}

// The subject of this test needs page A and page B in separate renderer processes: B lives on after the process of A
// ends. Flashwright's default isolation 'recycled' starts Chromium with --renderer-process-limit=1, so the two tabs share
// one process and the crash of A ends B too. The tag puts the test in the project `chromium-own-renderer` of
// playwright.storage.config.ts, which uses 'strict': the process model of a real browser. (Firefox and WebKit do not
// recycle a context, so their projects run it as it is.)
test('a lock of a page that crashed goes to the page that waits', { tag: '@own-renderer' }, async ({ browserName, context }) => {
    test.skip(browserName === 'webkit' && process.platform !== 'linux', 'a WebKit page is killed through /proc, which only Linux has')
    const name = nameOf()
    const a = await openPage(context, '/')
    const b = await openPage(context, '/other')
    expect(await hold(a, name)).toBe('held')
    const waiting = await waitBehind(b, name)
    const crashed = a.waitForEvent('crash')
    await crashPage(browserName, a)
    await test.step('the crash event of A comes', async () => {
        await crashed
    })
    await test.step('B gets the lock after A crashed', async () => {
        expect(await waiting.granted).toBe('granted')
    })
    // B lives on: its content process is not the one that ended.
    expect(await tryLock(b, name)).toBe(true)
})

interface GoBack {
    /** A page with no lock went to `/other` and back, and is the same document: the back/forward cache restored it. */
    controlRestored: boolean
    /** Page A (whose lock B took) is the same document after `goBack()`. */
    sameDocument: boolean
    /** The `persisted` values of the `pageshow` events of A's document after `goBack()`. */
    pageShows: boolean[]
    /** The locks that A's own code thinks it holds after `goBack()`. */
    heldHere: string[]
    /** `tryLock` in A after `goBack()`, while B holds the lock. */
    tryLock: boolean
}

/**
 * Goes to `/other` and back, and resolves at the `pageshow` event of the page that shows after `goBack()` (a page that
 * the back/forward cache restores has no `load` event, so `goBack()` waits only for the commit). The `pageshow` of the
 * `/other` document is told apart by its document id.
 */
async function awayAndBack(page: Page, step: string, whileAway?: () => Promise<void>): Promise<void> {
    await page.goto(`${server.url}/other`)
    const other = (await documentState(page)).id
    await whileAway?.()
    const shown = page.waitForEvent('console', (message) => {
        const [word, , id] = message.text().split(' ')
        return word === 'pageshow' && id !== other
    })
    await test.step(step, async () => {
        await page.goBack({ waitUntil: 'commit' })
        await shown
    })
}

/** Whether the back/forward cache restores a page with no lock: it goes to `/other` and back. */
async function controlRestored(context: BrowserContext): Promise<boolean> {
    const page = await openPage(context, '/')
    const before = await documentState(page)
    await awayAndBack(page, 'the control page goes back and shows')
    const after = await documentState(page)
    await page.close()
    return after.id === before.id
}

/**
 * A holds a lock; B queues a hold of it (it resolves at the grant and keeps the lock, as an adopting page does); A goes
 * to `/other`; B gets the lock; A goes back. Gives what each engine does at `goBack()`.
 */
async function navigateAwayAndBack(context: BrowserContext, name: string, onA?: (a: Page) => Promise<void>): Promise<GoBack> {
    const control = await controlRestored(context)
    const a = await openPage(context, '/')
    const b = await openPage(context, '/other')
    await onA?.(a)
    expect(await hold(a, name)).toBe('held')
    const before = await documentState(a)
    const bHolds = track(hold(b, name))
    expect(await tryLock(b, name), 'tryLock in B while A holds the lock').toBe(false)
    expect(bHolds.settled(), 'the queued request of B resolved while A holds the lock').toBe(false)
    await awayAndBack(a, 'A goes back and shows', () =>
        test.step('B gets the lock after A navigated away', async () => {
            expect(await bHolds.promise).toBe('held')
        })
    )
    const after = await documentState(a)
    const record = {
        controlRestored: control,
        sameDocument: after.id === before.id,
        pageShows: after.pageShows,
        heldHere: await heldHere(a),
        tryLock: await tryLock(a, name),
    }
    test.info().annotations.push({ type: 'goBack', description: JSON.stringify({ ...record, reasons: after.notRestoredReasons }) })
    return record
}

/** What each engine does at `goBack()`, as Playwright starts it (see the facts file, row S3.3). */
const GO_BACK: Record<string, GoBack> = {
    chromium: { controlRestored: false, sameDocument: false, pageShows: [false], heldHere: [], tryLock: false },
    firefox: { controlRestored: false, sameDocument: false, pageShows: [false], heldHere: [], tryLock: false },
    webkit: { controlRestored: false, sameDocument: false, pageShows: [false], heldHere: [], tryLock: false },
}

test('a lock of a page that navigated away goes to the page that waits', async ({ browserName, context }) => {
    expect(await navigateAwayAndBack(context, nameOf())).toEqual(GO_BACK[browserName])
})

test.describe('with the back/forward cache of Chromium on', () => {
    // Playwright starts Chromium with --disable-back-forward-cache. These tests start a browser without it. It is the
    // full Chromium in its new headless mode (channel 'chromium'): the headless shell of the other tests turns the cache
    // off in its embedder (the reason BackForwardCacheDisabledForDelegate).
    test.skip(({ browserName }) => browserName !== 'chromium', 'only Chromium has a switch of Playwright that turns its back/forward cache off')

    // The browser is ended with `kill()`, not with `browser.close()`. The full Chromium on macOS does a long teardown at
    // a graceful close (also with one plain page and no lock); when it passes 10 s, its "Teardown watchdog" records a
    // crash dump and ends the process with exit code 2. Under load that took up to 30 s, the whole test budget. No test
    // here reads the browser's own shutdown, and its profile is a temporary directory, which `kill()` also deletes.
    const made = new MadeForTest<BrowserContext>()
    let context: BrowserContext
    test.beforeEach(async ({ playwright }) => {
        await made.make(() => chromiumWithCache(playwright.chromium))
        context = made.value
    })
    test.afterEach(() => made.close())

    /** The reasons that Chromium gives to the DevTools protocol when it does not restore `page` from the cache. */
    async function notUsedReasons(page: Page): Promise<string[]> {
        const reasons: string[] = []
        const cdp = await context.newCDPSession(page)
        cdp.on('Page.backForwardCacheNotUsed', (event) => reasons.push(...event.notRestoredExplanations.map((each) => each.reason)))
        await cdp.send('Page.enable')
        return reasons
    }

    test('a page in the cache keeps its lock: a request queued before it left waits, and the page comes back holding the lock', async () => {
        const name = nameOf()
        // Positive control: this browser restores a page with no lock from the cache.
        expect(await controlRestored(context), 'the cache restored the control page').toBe(true)
        const a = await openPage(context, '/')
        const b = await openPage(context, '/other')
        const reasons = await notUsedReasons(a)
        expect(await hold(a, name)).toBe('held')
        const before = await documentState(a)
        const bHolds = track(hold(b, name))
        expect(await tryLock(b, name), 'tryLock in B while A holds the lock').toBe(false)
        await awayAndBack(a, 'A goes back and shows')
        const after = await documentState(a)
        // A is the same document (a `pageshow` with persisted true), and still holds its lock: B's request, which was
        // queued before A left, was not granted while A was in the cache.
        expect({
            sameDocument: after.id === before.id,
            pageShows: after.pageShows,
            heldHere: await heldHere(a),
            bGranted: bHolds.settled(),
            tryLockInB: await tryLock(b, name),
            reasons,
        }).toEqual({ sameDocument: true, pageShows: [false, true], heldHere: [name], bGranted: false, tryLockInB: false, reasons: [] })
        await a.close()
        await test.step('B gets the lock after A closed', async () => {
            expect(await bHolds.promise).toBe('held')
        })
    })

    for (const request of ['ifAvailable', 'queued'] as const) {
        test(`a new ${request} request for the lock of a page in the cache gets the lock, and the cache drops that page`, async () => {
            const name = nameOf()
            const a = await openPage(context, '/')
            const reasons = await notUsedReasons(a)
            expect(await hold(a, name)).toBe('held')
            const before = await documentState(a)
            await awayAndBack(a, 'A goes back and shows', async () => {
                // A is in the cache now. C is a page that starts and asks for A's lock.
                const c = await openPage(context, '/')
                if (request === 'ifAvailable') {
                    expect(await tryLock(c, name), 'tryLock in C while A is in the cache').toBe(true)
                } else {
                    await test.step('C gets the lock while A is in the cache', async () => {
                        expect(await waitLock(c, name)).toBe('granted')
                    })
                }
            })
            // A comes back as a new document: the cache dropped it because of C's request.
            const after = await documentState(a)
            expect({ sameDocument: after.id === before.id, pageShows: after.pageShows, heldHere: await heldHere(a), reasons }).toEqual({
                sameDocument: false,
                pageShows: [false],
                heldHere: [],
                reasons: ['WebLocksContention'],
            })
        })
    }

    // A page of the queue keeps a WebSocket (the connection), an IndexedDB connection (the store) and a BroadcastChannel
    // open while it lives. Each can change whether Chromium puts the page into the cache. For each resource: A holds it
    // and a lock; B queues a hold of the lock; A goes to `/other` and back. If Chromium does not cache A, A's document
    // ends: B gets the lock, and A comes back as a new document. If Chromium caches A, B waits as in the test above.
    // Chromium 159 caches A with each of the three, and A keeps its lock.
    const RESOURCES = {
        // Chromium closes the WebSocket when the page enters the cache (the page gets its `close` event), and caches it.
        websocket: { cached: true, reasons: [], bGranted: false, kept: { closed: ['websocket'], websockets: [3] } },
        indexeddb: { cached: true, reasons: [], bGranted: false, kept: { closed: [], websockets: [] } },
        broadcastchannel: { cached: true, reasons: [], bGranted: false, kept: { closed: [], websockets: [] } },
    }
    for (const [resource, expected] of Object.entries(RESOURCES)) {
        test(`a page in the cache with an open ${resource} and a lock`, async () => {
            const name = nameOf()
            const a = await openPage(context, '/')
            const b = await openPage(context, '/other')
            const reasons = await notUsedReasons(a)
            expect(await a.evaluate(([kind, db]) => ferrobaseTest.keepOpen(kind, db), [resource as 'websocket' | 'indexeddb' | 'broadcastchannel', name] as const)).toBe('open')
            expect(await hold(a, name)).toBe('held')
            const before = await documentState(a)
            const bHolds = track(hold(b, name))
            expect(await tryLock(b, name), 'tryLock in B while A holds the lock').toBe(false)
            await awayAndBack(a, 'A goes back and shows')
            const after = await documentState(a)
            const cached = after.id === before.id
            // A new document: the old one ended, so its lock went to B (the grant can come after the `pageshow`).
            const bGranted = cached ? bHolds.settled() : (await bHolds.promise) === 'held'
            const record = { cached, reasons, bGranted, heldHere: await heldHere(a), kept: await a.evaluate(() => ferrobaseTest.keptState()) }
            test.info().annotations.push({ type: resource, description: JSON.stringify({ ...record, notRestored: after.notRestoredReasons }) })
            expect(record).toEqual({ ...expected, heldHere: expected.cached ? [name] : [] })
        })
    }

    test('a new request for the lock of a page in the cache that keeps all three resources open gets the lock, and the cache drops that page', async () => {
        // The rule of the queue for an older entry of another owner: it makes a NEW lock request for that owner.
        const name = nameOf()
        const a = await openPage(context, '/')
        const reasons = await notUsedReasons(a)
        for (const resource of ['websocket', 'indexeddb', 'broadcastchannel'] as const) {
            expect(await a.evaluate(([kind, db]) => ferrobaseTest.keepOpen(kind, db), [resource, name] as const)).toBe('open')
        }
        expect(await hold(a, name)).toBe('held')
        const before = await documentState(a)
        await awayAndBack(a, 'A goes back and shows', async () => {
            const c = await openPage(context, '/')
            await test.step('C gets the lock while A is in the cache', async () => {
                expect(await waitLock(c, name)).toBe('granted')
            })
        })
        const after = await documentState(a)
        expect({ sameDocument: after.id === before.id, heldHere: await heldHere(a), reasons }).toEqual({
            sameDocument: false,
            heldHere: [],
            reasons: ['WebLocksContention'],
        })
    })
})

test('a lock of a page in the background stays, and is released when that page closes', async ({ browserName, context }) => {
    const name = nameOf()
    const a = await openPage(context, '/')
    const b = await openPage(context, '/other')
    expect(await hold(a, name)).toBe('held')
    await b.bringToFront()
    // Each headless page has its own window, so A is not hidden: this step does not reach a hidden page (see the facts
    // file, row S3.4). The pin fails when an engine starts to hide such a page; then the test covers that case too.
    expect(await a.evaluate(() => ferrobaseTest.visibility()), 'visibilityState of A after B.bringToFront()').toBe('visible')
    // A lives behind B: its lock stays, so its entries are not adopted.
    expect(await tryLock(b, name)).toBe(false)
    if (browserName === 'chromium') {
        // Chromium can also freeze A, as it does to a background page: a frozen page keeps its lock too.
        const cdp = await context.newCDPSession(a)
        await cdp.send('Page.setWebLifecycleState', { state: 'frozen' })
        expect(await tryLock(b, name), 'tryLock in B while A is frozen').toBe(false)
    }
    const waiting = await waitBehind(b, name)
    await a.close()
    await test.step('B gets the lock after A closed in the background', async () => {
        expect(await waiting.granted).toBe('granted')
    })
})

test('a shared lock refuses an exclusive request with ifAvailable, and two pages can hold it', async ({ context }) => {
    const name = nameOf()
    const a = await openPage(context, '/')
    const b = await openPage(context, '/other')
    const c = await openPage(context, '/')
    expect(await holdShared(a, name)).toBe('held')
    // A still holds its shared lock (its callback never ends): B gets the shared lock beside it.
    await test.step('B gets the shared lock while A holds it', async () => {
        expect(await holdShared(b, name)).toBe('held')
    })
    expect(await tryLock(c, name)).toBe(false)
    const waiting = await waitBehind(c, name)
    await a.close()
    // B still holds the shared lock: C's queued exclusive request has not been granted. The call to C comes first, so a
    // grant that C got before that call is seen.
    expect(await heldHere(c)).toEqual([])
    expect(waiting.settled(), 'C got the exclusive lock while B holds the shared lock').toBe(false)
    await b.close()
    await test.step('C gets the exclusive lock after A and B closed', async () => {
        expect(await waiting.granted).toBe('granted')
    })
    expect(await tryLock(c, name)).toBe(true)
})

test('navigator.locks.query lists the locks that other pages hold, by name', async ({ context }) => {
    const first = nameOf('-first')
    const second = nameOf('-second')
    const a = await openPage(context, '/')
    const b = await openPage(context, '/other')
    expect(await hold(a, first)).toBe('held')
    expect(await hold(a, second)).toBe('held')
    // The context is new for each test: the origin has these two held locks and no other.
    expect(await heldLocks(b)).toEqual([first, second].sort())
    expect(await heldHere(b)).toEqual([])
})

test('a BroadcastChannel message reaches every other page of the origin, and not its sender', async ({ context }) => {
    const channel = nameOf()
    const a = await openPage(context, '/')
    const b = await openPage(context, '/other')
    const c = await openPage(context, '/')
    for (const page of [a, b, c]) await listen(page, channel)
    // The channel of each page is known to the two others (see `listen` in the entry), so no message below races a
    // registration.
    for (const page of [a, b, c]) await ready(page, channel, 2)
    await say(a, channel, 'from a')
    await test.step('B and C get the message of A', async () => {
        expect(await heard(b, channel, 1)).toEqual(['from a'])
        expect(await heard(c, channel, 1)).toEqual(['from a'])
    })
    // B answers after it got the message of A. A message of A to itself would come before B's answer in A.
    await say(b, channel, 'from b')
    await test.step('A gets the message of B', async () => {
        expect(await heard(a, channel, 1)).toEqual(['from b'])
    })
    expect(await heard(c, channel, 2)).toEqual(['from a', 'from b'])
    // C posts after it got the message of B. So a message of B to itself would come in B before the message of C.
    await say(c, channel, 'from c')
    await test.step('B gets the message of C', async () => {
        expect(await heard(b, channel, 2)).toEqual(['from a', 'from c'])
    })
    expect(await heard(a, channel, 2)).toEqual(['from b', 'from c'])
})
