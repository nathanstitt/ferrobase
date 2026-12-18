import { type Browser, type BrowserContext, type BrowserServer, expect, type Page, test, type WebSocket } from '@playwright/test'
import { contextList, watchStack } from './contexts'
import { type Proxy, startProxy } from './proxy'
import { signIn, type UserName } from './sign-in'

// The offline write queue in the browser (sync 2c spec, section 14, "Browser"). Alice's pages load through a TCP proxy
// (e2e/proxy.ts): "offline" holds her new WebSocket connections and cuts the open ones, and the page itself still loads.
// Bob's and Carol's pages connect to the server directly. The example app stores its queue in IndexedDB
// (`indexedDbQueue()`); each test uses its own browser contexts, so each starts with an empty store. Each wait is on an
// event (a frame, a row, a text), never on a time.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const direct = `http://127.0.0.1:${port}`

interface Frame {
    t: string
    id?: string
    key?: string
    ok?: boolean
    ops?: { op?: string; set?: { name?: string; private?: boolean }; row?: { title?: string } }[]
}

interface Socket {
    socket: WebSocket
    sent: Frame[]
    received: Frame[]
    closed: Promise<unknown>
}

interface Opened {
    page: Page
    errors: string[]
    sockets: Socket[]
}

let proxy: Proxy | undefined
const contexts = contextList()
const opened: Opened[] = []

// The pages close before the proxy: a proxy that closes first makes each page behind it connect again to a closed port.
// After a failure `closeAll` first attaches the JS stack of each page (a page whose main thread was blocked shows where).
test.afterEach(async ({}, testInfo) => {
    const pages = opened.splice(0)
    await contexts.closeAll(testInfo)
    await proxy?.close()
    proxy = undefined
    for (const { errors } of pages) expect(errors).toEqual([])
})

const newContext = (browser: Browser) => contexts.newContext(browser)

/** Records the errors and the WebSocket frames of `page`. */
function watch(page: Page): Opened {
    const errors: string[] = []
    const sockets: Socket[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
        // With the URL of the message's source: a failed resource names no URL in its text.
        if (message.type() === 'error') errors.push(`${message.text()} (${message.location().url})`)
        // Any message of TanStack DB is a finding: the adapter must give core no reason for one.
        else if (message.text().includes('[TanStack DB]')) errors.push(message.text())
    })
    page.on('websocket', (socket) => {
        // A page that closes first ends the wait with an error, which no test reads.
        const closed = socket.waitForEvent('close', { timeout: 0 }).catch(() => undefined)
        const entry: Socket = { socket, sent: [], received: [], closed }
        socket.on('framesent', ({ payload }) => entry.sent.push(JSON.parse(String(payload)) as Frame))
        socket.on('framereceived', ({ payload }) => entry.received.push(JSON.parse(String(payload)) as Frame))
        sockets.push(entry)
    })
    const result = { page, errors, sockets }
    opened.push(result)
    return result
}

// The user that each context signed in as. A later page of the context opens signed in: the browser has the refresh
// cookie, and `localStorage` the id of the last user (an offline page opens that user's queue).
const signedIn = new WeakMap<BrowserContext, UserName>()

/**
 * Opens a page of the user named `user` at `base` in `context`: the first page of a context signs in. `wait: 'count'`
 * waits for the first load of the list (`notes-count`); a page that starts offline never shows it, so it takes
 * `wait: 'none'` (the `load` event of the document).
 */
async function open(context: BrowserContext, base: string, user: UserName, options: { wait: 'count' | 'none' } = { wait: 'count' }): Promise<Opened> {
    const page = await context.newPage()
    await watchStack(page)
    const result = watch(page)
    const before = signedIn.get(context)
    if (before === undefined) {
        await signIn(result.page, user, base)
        signedIn.set(context, user)
    } else {
        if (before !== user) throw new Error(`the context is signed in as ${before}, not ${user}`)
        await result.page.goto(`${base}/`)
    }
    if (options.wait === 'count') await expect(result.page.getByTestId('notes-count')).toBeVisible()
    return result
}

const add = async (page: Page, title: string) => {
    await page.getByTestId('note-title-input').fill(title)
    await page.getByTestId('note-add').click()
}

const rowWithTitle = (page: Page, title: string) => page.locator('[data-testid^="note-row-"]', { hasText: title })
const toggleOf = (page: Page, title: string) => rowWithTitle(page, title).locator('[data-testid^="note-toggle-private-"]')

/** The titles of the full list, in the order on the page. */
const titles = (page: Page) =>
    page.locator('[data-testid^="note-row-"] [data-testid^="note-title-"]').evaluateAll((elements) => elements.map((element) => element.textContent ?? ''))

/** The titles of the list that belong to this test (each title of a test holds its id). */
const ownTitles = async (page: Page) => (await titles(page)).filter((title) => title.includes(test.info().testId))

/**
 * Waits until the titles of this test on `page` are `want`, in order: the page checks at once and then at each change of
 * its DOM (a MutationObserver: an event, not a timed poll). A wait that never ends fails at the test's limit in this
 * named step.
 */
async function untilOwnTitles(page: Page, want: string[]): Promise<void> {
    await test.step(`wait until the titles of this test are ${JSON.stringify(want)}`, () =>
        page.evaluate(
            ({ want, id }) =>
                new Promise<void>((resolve) => {
                    const read = () =>
                        Array.from(document.querySelectorAll('[data-testid^="note-row-"] [data-testid^="note-title-"]'), (element) => element.textContent ?? '')
                            .filter((title) => title.includes(id))
                    const observer = new MutationObserver(() => check())
                    const check = () => {
                        if (JSON.stringify(read()) === JSON.stringify(want)) {
                            observer.disconnect()
                            resolve()
                        }
                    }
                    observer.observe(document.body, { subtree: true, childList: true, characterData: true })
                    check()
                }),
            { want, id: test.info().testId }
        )
    )
}

/** A title of this test. */
const titleOf = (name: string) => `${name} ${test.info().testId}`

/** The `write` frames that a socket sent. */
const writesOf = (socket: Socket | undefined) => socket?.sent.filter((frame) => frame.t === 'write') ?? []

/** The `write` frames that the sockets of a page sent, in order. */
const allWrites = (page: Opened) => page.sockets.flatMap((socket) => writesOf(socket))

async function throughProxy(): Promise<Proxy> {
    proxy = await startProxy(port)
    return proxy
}

const proxied = () => {
    if (!proxy) throw new Error('no proxy')
    return `http://127.0.0.1:${proxy.port}`
}

/** Takes the pages of the proxy offline: new WebSocket connections wait, the open ones are cut; the pages still load. */
async function goOffline(...pages: Opened[]): Promise<void> {
    if (!proxy) throw new Error('no proxy')
    proxy.holdSockets()
    proxy.cut()
    for (const page of pages) await page.sockets.at(-1)?.closed
}

test('offline changes show at once and reach the server in order, one time each', async ({ browser }) => {
    await throughProxy()
    const alice = await open(await newContext(browser), proxied(), 'alice')
    const bob = await open(await newContext(browser), direct, 'bob')
    const [x, y, z] = ['X', 'Y', 'Z'].map((name) => titleOf(`Offline order ${name}`))
    for (const title of [x, y]) await add(alice.page, title)
    await expect(rowWithTitle(bob.page, y)).toBeVisible()
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('0')
    const before = alice.sockets.length

    await goOffline(alice)
    await add(alice.page, z)
    await toggleOf(alice.page, x).click()
    await rowWithTitle(alice.page, y).locator('[data-testid^="note-delete-"]').click()
    await expect(rowWithTitle(alice.page, z)).toBeVisible()
    await expect(toggleOf(alice.page, x)).toHaveText('Make public')
    await expect(rowWithTitle(alice.page, y)).toHaveCount(0)
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('3')

    proxy?.release()
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('0')
    // X is private now: Bob does not read it. A fresh page of Alice reads what the server holds.
    await untilOwnTitles(bob.page, [z])
    const fresh = await open(await newContext(browser), direct, 'alice')
    await untilOwnTitles(fresh.page, await ownTitles(alice.page))
    await expect(toggleOf(fresh.page, x)).toHaveText('Make public')
    // The pages do not order Playwright's frame events: the test waits for the frames in the record.
    const sentAgain = () => alice.sockets.slice(before).flatMap((socket) => writesOf(socket))
    await expect.poll(() => sentAgain().map((frame) => frame.ops?.[0]?.op)).toEqual(['insert', 'update', 'delete'])
    expect(new Set(sentAgain().map((frame) => frame.key)).size).toBe(3)
})

test('a reload with a queue that is not empty shows the changes before a socket is open', async ({ browser }) => {
    await throughProxy()
    const alice = await open(await newContext(browser), proxied(), 'alice')
    const bob = await open(await newContext(browser), direct, 'bob')
    const [one, two] = ['one', 'two'].map((name) => titleOf(`Offline reload ${name}`))
    await goOffline(alice)
    await add(alice.page, one)
    await add(alice.page, two)
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('2')
    // `queue-entries` counts a write from its creation; a reload before its store step ends would lose it.
    await expect(alice.page.getByTestId('queue-saving')).toHaveText('0')

    const before = alice.sockets.length
    await alice.page.reload()
    await expect(rowWithTitle(alice.page, one)).toBeVisible()
    await expect(rowWithTitle(alice.page, two)).toBeVisible()
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('2')
    expect(alice.sockets.slice(before).map((socket) => socket.received.length)).toEqual(alice.sockets.slice(before).map(() => 0))

    proxy?.release()
    await expect(rowWithTitle(bob.page, one)).toHaveCount(1)
    await expect(rowWithTitle(bob.page, two)).toHaveCount(1)
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('0')
    await expect(rowWithTitle(bob.page, one)).toHaveCount(1)
})

test('a new page in the same context gets the queue of a page that closed', async ({ browser }) => {
    await throughProxy()
    const context = await newContext(browser)
    const alice = await open(context, proxied(), 'alice')
    const bob = await open(await newContext(browser), direct, 'bob')
    const [one, two] = ['one', 'two'].map((name) => titleOf(`Offline new page ${name}`))
    await goOffline(alice)
    await add(alice.page, one)
    await add(alice.page, two)
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('2')
    await expect(alice.page.getByTestId('queue-saving')).toHaveText('0')
    await alice.page.close()

    const again = await open(context, proxied(), 'alice', { wait: 'none' })
    await expect(rowWithTitle(again.page, one)).toBeVisible()
    await expect(rowWithTitle(again.page, two)).toBeVisible()
    proxy?.release()
    await expect(again.page.getByTestId('queue-entries')).toHaveText('0')
    await expect(rowWithTitle(bob.page, one)).toHaveCount(1)
    await expect(rowWithTitle(bob.page, two)).toHaveCount(1)
})

test('a lost answer and a reload: the new page sends the same key, and the row exists one time', async ({ browser }) => {
    const server = await throughProxy()
    const alice = await open(await newContext(browser), proxied(), 'alice')
    const bob = await open(await newContext(browser), direct, 'bob')
    const title = titleOf('Offline lost answer')
    server.freezeReplies()
    await add(alice.page, title)
    // The server applied it: Bob sees it. Alice got no answer.
    await expect(rowWithTitle(bob.page, title)).toBeVisible()
    // Bob's page does not order the frame events of Alice's page: the test waits for the frame in the record.
    const written = () => allWrites(alice).find((frame) => frame.ops?.[0]?.row?.title === title)
    await expect.poll(() => written()?.key).toBeDefined()
    const old = written()

    await goOffline(alice)
    const before = alice.sockets.length
    await alice.page.reload()
    await expect(rowWithTitle(alice.page, title)).toBeVisible()
    server.release()
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('0')
    // The page's text does not order Playwright's frame events: the test waits for the answer in the record. A
    // socket's frames come in their order, so its write frames are in the record before the answer.
    const sentAgain = () => alice.sockets.slice(before).flatMap((socket) => writesOf(socket))
    const answer = () => alice.sockets.slice(before).flatMap((socket) => socket.received).find((frame) => frame.t === 'writeResult' && frame.id === sentAgain()[0]?.id)
    await expect.poll(() => answer()?.ok).toBe(true)
    expect(sentAgain().map((frame) => frame.key)).toEqual([old?.key])
    await expect(rowWithTitle(bob.page, title)).toHaveCount(1)
    await expect(rowWithTitle(alice.page, title)).toHaveCount(1)
})

test('an offline edit of a note that another user deleted leaves the screen and shows not_found', async ({ browser }) => {
    await throughProxy()
    const alice = await open(await newContext(browser), proxied(), 'alice')
    const carol = await open(await newContext(browser), direct, 'carol')
    const title = titleOf('Offline deleted')
    await add(alice.page, title)
    await expect(rowWithTitle(carol.page, title)).toBeVisible()
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('0')

    await goOffline(alice)
    await toggleOf(alice.page, title).click()
    await rowWithTitle(carol.page, title).locator('[data-testid^="note-delete-"]').click()
    await expect(rowWithTitle(carol.page, title)).toHaveCount(0)
    // Carol's row leaves her screen at once, before her delete is on the wire; her queue is empty only after the server's
    // answer. Without this wait Alice's edit can reach the server first and apply (seen under load).
    await expect(carol.page.getByTestId('queue-entries')).toHaveText('0')
    // While Alice is offline her change stays on the screen (fact O15): the row, with her edit.
    await expect(toggleOf(alice.page, title)).toHaveText('Make public')
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('1')

    proxy?.release()
    await expect(rowWithTitle(alice.page, title)).toHaveCount(0)
    const refused = alice.page.locator('[data-testid^="refused-row-"]')
    await expect(refused).toHaveCount(1)
    await expect(refused.locator('[data-testid^="refused-code-"]')).toHaveText('not_found')
    await refused.locator('[data-testid^="refused-dismiss-"]').click()
    await expect(refused).toHaveCount(0)
    await alice.page.reload()
    await expect(alice.page.getByTestId('notes-count')).toBeVisible()
    await expect(alice.page.locator('[data-testid^="refused-row-"]')).toHaveCount(0)
    await expect(rowWithTitle(alice.page, title)).toHaveCount(0)
})

test('a tab that closes with unsent notes: the other tab shows them and sends them', async ({ browser }) => {
    await throughProxy()
    const context = await newContext(browser)
    const tabA = await open(context, proxied(), 'alice')
    const tabB = await open(context, proxied(), 'alice')
    const bob = await open(await newContext(browser), direct, 'bob')
    const [one, two] = ['one', 'two'].map((name) => titleOf(`Offline tab ${name}`))
    await goOffline(tabA, tabB)
    await add(tabA.page, one)
    await add(tabA.page, two)
    await expect(tabA.page.getByTestId('queue-entries')).toHaveText('2')
    await expect(tabA.page.getByTestId('queue-saving')).toHaveText('0')
    await tabA.page.close()

    await expect(rowWithTitle(tabB.page, one)).toBeVisible()
    await expect(rowWithTitle(tabB.page, two)).toBeVisible()
    await expect(tabB.page.getByTestId('queue-entries')).toHaveText('2')
    proxy?.release()
    await expect(tabB.page.getByTestId('queue-entries')).toHaveText('0')
    await expect(rowWithTitle(bob.page, one)).toHaveCount(1)
    await expect(rowWithTitle(bob.page, two)).toHaveCount(1)
    // Tab B wrote nothing of its own: every write frame of its sockets (the socket that waited in the proxy was made
    // at the cut) is one of tab A's. The pages do not order Playwright's frame events: the test waits for the frames.
    await expect.poll(() => allWrites(tabB).map((frame) => frame.ops?.[0]?.row?.title)).toEqual([one, two])
    expect(new Set(allWrites(tabB).map((frame) => frame.key)).size).toBe(2)
})

test.describe('with the back/forward cache of Chromium on', () => {
    // Playwright starts Chromium with --disable-back-forward-cache, and its headless shell turns the cache off. This test
    // starts the full Chromium (channel 'chromium') without the switch, as e2e/storage/locks.spec.ts does, and ends it
    // with `kill()` (see that file for why).
    test.skip(({ browserName }) => browserName !== 'chromium', 'only Chromium has a back/forward cache that a test can turn on')

    let launched: BrowserServer | undefined
    test.afterEach(async ({}, testInfo) => {
        await contexts.closeAll(testInfo)
        await launched?.kill()
        launched = undefined
    })

    // The two tabs see the same server row, so a toggle gives the same value in both. The user's name is a text: tab
    // A's older value and tab B's newer value differ, and the server keeps the one that it applies last.
    test('the order over tabs: a tab in the back/forward cache with an older edit; the newer edit of another tab wins', async ({ playwright }) => {
        launched = await playwright.chromium.launchServer({ channel: 'chromium', ignoreDefaultArgs: ['--disable-back-forward-cache'] })
        const cached = await playwright.chromium.connect(launched.wsEndpoint())
        await throughProxy()
        const context = await contexts.newContext(cached)
        const [start, older, newer] = ['start', 'older', 'newer'].map((name) => titleOf(`Name ${name}`))
        const note = titleOf('Offline cache note')
        const tabA = await open(context, proxied(), 'alice')
        await tabA.page.getByTestId('author-name').fill(start)
        await tabA.page.getByTestId('author-save').click()
        await expect(tabA.page.getByTestId('author-delete')).toBeVisible()
        await add(tabA.page, note)
        await expect(tabA.page.getByTestId('queue-entries')).toHaveText('0')
        const tabB = await open(context, proxied(), 'alice')
        const bob = await open(await newContext(cached), direct, 'bob')
        await expect(rowWithTitle(bob.page, note)).toContainText(start)

        // The reasons that Chromium gives when it does not restore tab A from the cache.
        const reasons: string[] = []
        const cdp = await context.newCDPSession(tabA.page)
        cdp.on('Page.backForwardCacheNotUsed', (event) => reasons.push(...event.notRestoredExplanations.map((each) => each.reason)))
        await cdp.send('Page.enable')
        await tabA.page.evaluate(() => {
            const shows: boolean[] = []
            ;(window as unknown as { shows: boolean[] }).shows = shows
            window.addEventListener('pageshow', (event) => shows.push(event.persisted))
        })

        await goOffline(tabA, tabB)
        await tabA.page.getByTestId('author-name').fill(older)
        await tabA.page.getByTestId('author-save').click()
        await expect(tabA.page.getByTestId('queue-entries')).toHaveText('1')
        // Tab A goes to another page (the lab page of another origin, which opens no connection): into the cache.
        await tabA.page.goto(`${direct}/memo`)
        await tabB.page.getByTestId('author-name').fill(newer)
        await tabB.page.getByTestId('author-save').click()
        proxy?.release()
        await expect(tabB.page.getByTestId('queue-entries')).toHaveText('0')
        await expect(rowWithTitle(bob.page, note)).toContainText(newer)
        // Tab B wrote nothing before the cut, and the socket that waited in the proxy was made at the cut. The pages do
        // not order Playwright's frame events: the test waits for the frames.
        await expect.poll(() => allWrites(tabB).map((frame) => frame.ops?.[0]?.set?.name)).toEqual([older, newer])
        expect(new Set(allWrites(tabB).map((frame) => frame.key)).size).toBe(2)

        // Positive control: tab A was in the cache, and the lock request of tab B made Chromium drop it.
        await tabA.page.goBack()
        const shows = await tabA.page.evaluate(() => (window as unknown as { shows?: boolean[] }).shows ?? [])
        expect({ restored: shows.includes(true), reasons }).toEqual({ restored: false, reasons: ['WebLocksContention'] })
    })
})

test('sign-out deletes the queue of the origin', async ({ browser }) => {
    await throughProxy()
    const aliceContext = await newContext(browser)
    const alice = await open(aliceContext, proxied(), 'alice')
    const bob = await open(await newContext(browser), direct, 'bob')
    const [gone, marker] = ['gone', 'marker'].map((name) => titleOf(`Offline sign-out ${name}`))
    await goOffline(alice)
    await add(alice.page, gone)
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('1')
    // A second connection to the database of the queue, which stays open at `versionchange`: the delete of the sign-out
    // waits for it, so the sign-out stays in its middle until the test closes this connection. The page shows the
    // sign-in form only when the sign-out ended; before, a new sign-in would start beside a queue that is not deleted.
    type Blocker = { queueBlocker?: IDBDatabase; queueDeleteAsked?: boolean }
    await alice.page.evaluate(
        () =>
            new Promise<void>((resolve, reject) => {
                void indexedDB.databases().then((listed) => {
                    const name = listed.map((each) => each.name ?? '').find((each) => each.startsWith('ferrobase-queue-'))
                    if (name === undefined) return reject(new Error('no queue database'))
                    const req = indexedDB.open(name)
                    req.onerror = () => reject(req.error)
                    req.onsuccess = () => {
                        const blocker = window as unknown as Blocker
                        blocker.queueBlocker = req.result
                        req.result.onversionchange = () => {
                            blocker.queueDeleteAsked = true
                        }
                        resolve()
                    }
                }, reject)
            })
    )
    await alice.page.getByTestId('sign-out').click()
    await alice.page.waitForFunction(() => (window as unknown as Blocker).queueDeleteAsked === true)
    await expect(alice.page.getByTestId('sign-in')).toHaveCount(0)
    await expect(alice.page.getByTestId('signing-out')).toBeVisible()
    await alice.page.evaluate(() => (window as unknown as Blocker).queueBlocker?.close())
    // `auth.signOut()` deleted the queue (the connection's `onSignOut`), and the page shows the sign-in form.
    await expect(alice.page.getByTestId('sign-in')).toBeVisible()
    const names = await alice.page.evaluate(async () => (await indexedDB.databases()).map((each) => each.name ?? ''))
    expect(names.filter((name) => name.startsWith('ferrobase-queue-'))).toEqual([])

    // A new page of Alice in the same origin would load and send a queue that the sign-out left, in order: its `gone`
    // before the marker that it writes. So when Bob has the marker, he would have `gone` too.
    proxy?.release()
    // The session ended: the new page signs in again.
    signedIn.delete(aliceContext)
    const again = await open(aliceContext, proxied(), 'alice')
    await add(again.page, marker)
    await expect(rowWithTitle(bob.page, marker)).toBeVisible()
    await expect(rowWithTitle(bob.page, gone)).toHaveCount(0)
})

test('queue-mode shows persistent', async ({ browser }) => {
    const alice = await open(await newContext(browser), direct, 'alice')
    await expect(alice.page.getByTestId('queue-mode')).toHaveText('persistent')
})

test('a change of another user shows while an own change waits for its answer', async ({ browser }) => {
    await throughProxy()
    const alice = await open(await newContext(browser), proxied(), 'alice')
    const bob = await open(await newContext(browser), direct, 'bob')
    const [x, y] = ['X', 'Y'].map((name) => titleOf(`Offline waits ${name}`))
    await add(alice.page, x)
    await expect(rowWithTitle(bob.page, x)).toBeVisible()
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('0')

    proxy?.holdUplink()
    await toggleOf(alice.page, x).click()
    await expect(toggleOf(alice.page, x)).toHaveText('Make public')
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('1')
    await add(bob.page, y)
    await expect(rowWithTitle(alice.page, y)).toBeVisible()
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('1')
    await expect(toggleOf(alice.page, x)).toHaveText('Make public')

    proxy?.release()
    await expect(alice.page.getByTestId('queue-entries')).toHaveText('0')
    // X is private now: Bob no longer reads it.
    await expect(rowWithTitle(bob.page, x)).toHaveCount(0)
})
