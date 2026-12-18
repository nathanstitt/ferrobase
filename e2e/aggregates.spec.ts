import { type Browser, expect, type Page, test as base, type WebSocket } from '@playwright/test'
import { contextList } from './contexts'
import { type Proxy, startProxy } from './proxy'
import { signIn, type UserName } from './sign-in'

// The live count of public notes (design 2b, section 9). The count comes from an aggregate that the server runs at most
// once per interval after a change, so it can lag the list: each wait is for the count to EQUAL a number that the test
// computes from what it created, with the normal polling of `expect`. A baseline is read from the list of the page after
// the page has loaded the server's rows, and the count must equal it before the test goes on.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')

interface Opened {
    page: Page
    errors: string[]
    /** The frames that the server sent on each WebSocket of the page, by the type `t`. */
    received: string[][]
    /** The same for the frames that the page sent. */
    sent: string[][]
    closed: Promise<unknown>[]
}

const opened: Opened[] = []
const contexts = contextList()
let proxy: Proxy | undefined

const test = base.extend({})

// The pages close before the proxy. A proxy that closes first ends the WebSocket of a page behind it, and that page
// connects again (after 250 ms) to a port that nobody listens on: its console error came into `errors` whenever the
// contexts took longer than that to close (under load).
test.afterEach(async ({}, testInfo) => {
    const pages = opened.splice(0)
    await contexts.closeAll(testInfo)
    await proxy?.close()
    proxy = undefined
    for (const { errors } of pages) expect(errors).toEqual([])
})

// Opens a page of the user named `user` at `base`: the page signs in as that user.
async function open(browser: Browser, base: string, user: UserName): Promise<Opened> {
    const page = await (await contexts.newContext(browser)).newPage()
    const result: Opened = { page, errors: [], received: [], sent: [], closed: [] }
    page.on('pageerror', (error) => result.errors.push(error.message))
    page.on('console', (message) => {
        if (message.type() === 'error') result.errors.push(message.text())
        // Any message of TanStack DB is a finding: the adapter must give core no reason for one.
        else if (message.text().includes('[TanStack DB]')) result.errors.push(message.text())
    })
    page.on('websocket', (socket: WebSocket) => {
        const types: string[] = []
        const sentTypes: string[] = []
        result.received.push(types)
        result.sent.push(sentTypes)
        // A page that closes first ends the wait with an error, which no test reads.
        result.closed.push(socket.waitForEvent('close', { timeout: 0 }).catch(() => undefined))
        socket.on('framereceived', ({ payload }) => types.push((JSON.parse(String(payload)) as { t: string }).t))
        socket.on('framesent', ({ payload }) => sentTypes.push((JSON.parse(String(payload)) as { t: string }).t))
    })
    await signIn(page, user, base)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    opened.push(result)
    return result
}

const direct = `http://127.0.0.1:${port}`

const add = async (page: Page, title: string, isPrivate = false) => {
    await page.getByTestId('note-title-input').fill(title)
    // Set the switch to the wanted state, whatever its state is now.
    const switchRoot = page.getByTestId('note-private-switch')
    if ((await switchRoot.locator('input').isChecked()) !== isPrivate) await switchRoot.click()
    await page.getByTestId('note-add').click()
}

const rowWithTitle = (page: Page, title: string) => page.locator('[data-testid^="note-row-"]', { hasText: title })

const remove = (page: Page, title: string) => rowWithTitle(page, title).locator('[data-testid^="note-delete-"]').click()

/**
 * The public notes in the list of the page: every row that the page shows, except the own rows that are private (they
 * have the button "Make public"). The user cannot read the private notes of another user, so no such row is there.
 * Read it only when the list has the server's rows and nothing is being written.
 */
const publicNotesInList = (page: Page) =>
    page.locator('[data-testid^="note-row-"]').evaluateAll((rows) => rows.filter((row) => !(row.textContent ?? '').includes('Make public')).length)

/**
 * Waits until the server answered every write that the page sent. A test ends with the deletes of its own notes, and
 * its context closes after this. The reason: the tests find a note by its title (`rowWithTitle`, strict), and the two
 * tests of this file reuse no title, but a note left behind by an attempt that failed half way would make such a
 * locator match two rows. (No spec of the suite depends on an empty list any more.)
 */
async function writesAnswered(page: Opened): Promise<void> {
    const count = (frames: string[][], type: string) => frames.flat().filter((frame) => frame === type).length
    await expect.poll(() => count(page.sent, 'write') === count(page.received, 'writeResult')).toBe(true)
}

const countText = (total: number) => `Public notes: ${total}`

/** The count of the page equals the public notes of its list: the baseline of a test. */
async function baseline(page: Page): Promise<number> {
    const total = await publicNotesInList(page)
    await expect(page.getByTestId('public-count')).toHaveText(countText(total))
    return total
}

test('the count of public notes is right at load and follows adds and deletes of this user and of another user', async ({ browser }) => {
    const aliceOpened = await open(browser, direct, 'alice')
    const bobOpened = await open(browser, direct, 'bob')
    const [alice, bob] = [aliceOpened.page, bobOpened.page]
    const start = await baseline(alice)

    // An add by this user.
    await add(alice, 'Agg A')
    await expect(alice.getByTestId('public-count')).toHaveText(countText(start + 1))

    // An add by another user, in another browser context.
    await add(bob, 'Agg B')
    await expect(alice.getByTestId('public-count')).toHaveText(countText(start + 2))

    // A private note of Bob does not count, and Alice may not read it. Bob's delete of 'Agg B' comes after it on the one
    // connection, so Alice's count can only reach `start + 1` when the aggregate ran after both: a count that included
    // the private note would show `start + 2` here, never `start + 1`.
    await add(bob, 'Agg P', true)
    await expect(rowWithTitle(bob, 'Agg P')).toBeVisible()
    await remove(bob, 'Agg B')
    await expect(alice.getByTestId('public-count')).toHaveText(countText(start + 1))
    await expect(rowWithTitle(alice, 'Agg P')).toHaveCount(0)

    // A delete by this user.
    await remove(alice, 'Agg A')
    await expect(alice.getByTestId('public-count')).toHaveText(countText(start))

    await remove(bob, 'Agg P')
    await expect(rowWithTitle(bob, 'Agg P')).toHaveCount(0)
    await writesAnswered(aliceOpened)
    await writesAnswered(bobOpened)
})

test('the count is right after a real cut of the connection and a reconnect, with no reload, and leaves out a private note', async ({ browser }) => {
    const bob = await open(browser, direct, 'bob')
    proxy = await startProxy(port)
    const alice = await open(browser, `http://127.0.0.1:${proxy.port}`, 'alice')
    const start = await baseline(alice.page)
    await alice.page.evaluate(() => ((window as unknown as { marker: number }).marker = 7))

    proxy.hold()
    proxy.cut()
    await alice.closed[0]
    // While Alice is away: one public note, and one private note that she may not read.
    await add(bob.page, 'Agg R1')
    await add(bob.page, 'Agg R2', true)
    await expect(rowWithTitle(bob.page, 'Agg R2')).toBeVisible()
    // Both writes are stored before Alice comes back, so the snapshot of her new connection reads both: a count that
    // included the private note would be `start + 2` from its first value on, never `start + 1`.
    await writesAnswered(bob)
    proxy.release()

    await expect(alice.page.getByTestId('public-count')).toHaveText(countText(start + 1))
    // The new connection asked for the aggregate again and got a snapshot. The page's text does not order Playwright's
    // frame events, so the test waits for the frame in the record.
    await expect.poll(() => alice.received.slice(1).some((types) => types.includes('aggSnapshot'))).toBe(true)
    expect(await alice.page.evaluate(() => (window as unknown as { marker?: number }).marker)).toBe(7)
    await expect(rowWithTitle(alice.page, 'Agg R1')).toBeVisible()
    await expect(rowWithTitle(alice.page, 'Agg R2')).toHaveCount(0)

    await remove(bob.page, 'Agg R1')
    await remove(bob.page, 'Agg R2')
    await expect(alice.page.getByTestId('public-count')).toHaveText(countText(start))
    await writesAnswered(bob)
})
