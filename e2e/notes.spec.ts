import { type BrowserContext, expect, type Page, test as base } from '@playwright/test'
import { contextList } from './contexts'
import { testId } from './test-id'

interface Opened {
    page: Page
    errors: string[]
}

// Each test collects the page errors and console errors of the pages it opens; the fixture closes their contexts and
// asserts that the list is empty when the test ends.
const test = base.extend<{ open: (user: string) => Promise<Page> }>({
    open: async ({ browser }, use, testInfo) => {
        const contexts = contextList()
        const opened: Opened[] = []
        await use(async (user) => {
            const result = await openPage(await contexts.newContext(browser), user)
            opened.push(result)
            return result.page
        })
        await contexts.closeAll(testInfo)
        for (const { errors } of opened) expect(errors).toEqual([])
    },
})

// Opens a page of the user named `user` in `context`: the URL holds the user id, `testId(user)`.
const openPage = async (context: BrowserContext, user: string): Promise<Opened> => {
    const page = await context.newPage()
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
        // TanStack DB puts `[TanStack DB]` in each of its own console messages (for example "orderBy
        // with limit requires an index", "Join requires an index", "Index suggestion"). The adapter must
        // give core no reason for any of them, so each one fails the test, whatever its type.
        else if (message.text().includes('[TanStack DB]')) errors.push(message.text())
    })
    await page.goto(`/?user=${testId(user)}`)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    return { page, errors }
}

const add = async (page: Page, title: string, isPrivate = false) => {
    await page.getByTestId('note-title-input').fill(title)
    // Set the switch to the wanted state, whatever its state is now.
    const switchRoot = page.getByTestId('note-private-switch')
    if ((await switchRoot.locator('input').isChecked()) !== isPrivate) await switchRoot.click()
    await page.getByTestId('note-add').click()
}

// The raw text of each row's title (not the input, whose test id also starts with `note-title-`): `toHaveText` with a string would hide spaces.
const rawTitles = (page: Page) => page.locator('[data-testid^="note-row-"] [data-testid^="note-title-"]').evaluateAll((elements) => elements.map((element) => element.textContent ?? ''))

const rowWithTitle = (page: Page, title: string) => page.locator('[data-testid^="note-row-"]', { hasText: title })

test('a note that Alice adds appears on Bob\'s page with no reload', async ({ open }) => {
    const alice = await open('alice')
    const bob = await open('bob')
    await add(alice, 'Shared note one')
    await expect(rowWithTitle(alice, 'Shared note one')).toBeVisible()
    await expect(rowWithTitle(bob, 'Shared note one')).toBeVisible()
})

test('a private note is hidden from Bob, appears when made public, and leaves when made private again', async ({ open }) => {
    const alice = await open('alice')
    const bob = await open('bob')
    await add(alice, 'Secret note two', true)
    await expect(rowWithTitle(alice, 'Secret note two')).toBeVisible()
    // a marker note proves that Bob's page has the later change, so "not visible" is not a race
    await add(alice, 'Marker two')
    await expect(rowWithTitle(bob, 'Marker two')).toBeVisible()
    await expect(rowWithTitle(bob, 'Secret note two')).toHaveCount(0)

    await rowWithTitle(alice, 'Secret note two').locator('[data-testid^="note-toggle-private-"]').click()
    await expect(rowWithTitle(bob, 'Secret note two')).toBeVisible()

    await rowWithTitle(alice, 'Secret note two').locator('[data-testid^="note-toggle-private-"]').click()
    await expect(rowWithTitle(bob, 'Secret note two')).toHaveCount(0)
})

// What the count comparison proves: after the rejection the count equals the value it had before. It
// cannot show that the optimistic row was on screen first. The test proves the end state: the refusal of the
// server's hook is in the list of refused writes with its code and message (the example uses the offline queue,
// so a refusal does not come through the write's transaction: sync 2c spec, decision 28), the count is back, and
// no row with a blank title stays on Alice's page or, after a marker note, on Bob's page.
test('a note with a blank title is refused: the refusal shows and the row does not stay', async ({ open }) => {
    const alice = await open('alice')
    const bob = await open('bob')
    // `notes-count` appears when the first sync has loaded, and a first note makes `before` include the
    // server's data and stable: the tests of this file run one after another in one worker.
    await add(alice, 'Note three first')
    await expect(rowWithTitle(alice, 'Note three first')).toBeVisible()
    const before = (await alice.getByTestId('notes-count').textContent()) ?? ''

    await add(alice, '   ')
    // The refusal of server code (`rejected`) is in the list of refused writes, and it names the field: the message shows
    // under the title input too (server-code.spec.ts has the field error).
    const refused = alice.locator('[data-testid^="refused-row-"]')
    await expect(refused.locator('[data-testid^="refused-message-"]')).toHaveText('A note needs a title')
    await expect(refused.locator('[data-testid^="refused-code-"]')).toHaveText('rejected')
    await expect(alice.getByTestId('note-title-error')).toHaveText('A note needs a title')
    await expect(alice.getByTestId('note-error')).toHaveCount(0)
    await expect(alice.getByTestId('notes-count')).toHaveText(before)
    await expect.poll(async () => (await rawTitles(alice)).filter((title) => title.trim() === '')).toEqual([])

    await add(alice, 'Marker three')
    await expect(rowWithTitle(bob, 'Marker three')).toBeVisible()
    await expect.poll(async () => (await rawTitles(bob)).filter((title) => title.trim() === '')).toEqual([])
})

test('the hook trims the title', async ({ open }) => {
    const alice = await open('alice')
    const bob = await open('bob')
    await add(alice, '   Padded note four   ')
    const title = rowWithTitle(bob, 'Padded note four').locator('[data-testid^="note-title-"]')
    // exact text: no whitespace normalisation, so an untrimmed stored title fails
    await expect.poll(() => title.evaluate((element) => element.textContent)).toBe('Padded note four')
})

test('Bob has no delete button on Alice\'s note, and Alice can delete it for both', async ({ open }) => {
    const alice = await open('alice')
    const bob = await open('bob')
    await add(alice, 'Note five to delete')
    await expect(rowWithTitle(bob, 'Note five to delete')).toBeVisible()
    await expect(rowWithTitle(bob, 'Note five to delete').locator('[data-testid^="note-delete-"]')).toHaveCount(0)
    await rowWithTitle(alice, 'Note five to delete').locator('[data-testid^="note-delete-"]').click()
    await expect(rowWithTitle(bob, 'Note five to delete')).toHaveCount(0)
})

// The screen shows Bob no delete button on Alice's note (the test above). That the server, and not only
// the screen, refuses his delete is tested from a real client in client/tests/rules.test.ts: the UI has no
// way to send it.
test('Carol, an admin, has a delete button on Alice\'s note, and her delete removes it for Alice and Bob', async ({ open }) => {
    const alice = await open('alice')
    const bob = await open('bob')
    const carol = await open('carol')
    await add(alice, 'Note seven for the admin')
    await expect(rowWithTitle(bob, 'Note seven for the admin')).toBeVisible()
    // Carol can delete it but not change it: the update rule is the owner's only.
    const carolsRow = rowWithTitle(carol, 'Note seven for the admin')
    await expect(carolsRow.locator('[data-testid^="note-delete-"]')).toBeVisible()
    await expect(carolsRow.locator('[data-testid^="note-toggle-private-"]')).toHaveCount(0)
    await carolsRow.locator('[data-testid^="note-delete-"]').click()
    await expect(rowWithTitle(alice, 'Note seven for the admin')).toHaveCount(0)
    await expect(rowWithTitle(bob, 'Note seven for the admin')).toHaveCount(0)
    await expect(carolsRow).toHaveCount(0)
})

test('a reload shows the stored notes',async ({ open }) => {
    const alice = await open('alice')
    await add(alice, 'Note six stays')
    await expect(rowWithTitle(alice, 'Note six stays')).toBeVisible()
    // The row shows before the write is stored (the offline queue's overlay): a reload before the store loses it.
    await expect(alice.getByTestId('queue-saving')).toHaveText('0')
    await alice.reload()
    await expect(rowWithTitle(alice, 'Note six stays')).toBeVisible()
})

// The titles of the "First five" list, in the order on the page.
const firstFive = (page: Page) => page.locator('[data-testid^="first-five-row-"]').evaluateAll((elements) => elements.map((element) => element.textContent ?? ''))

// The titles of the full list of the page, in no order.
const allTitles = (page: Page) => page.locator('[data-testid^="note-row-"] [data-testid^="note-title-"]').evaluateAll((elements) => elements.map((element) => element.textContent ?? ''))

// Two titles by their UTF-8 bytes, the order of the server's window.
const byBytes = (a: string, b: string) => Buffer.compare(Buffer.from(a), Buffer.from(b))

/**
 * What the "First five" list of a user must show: the first five, by bytes, of the titles that the user's full list
 * held at the start of the test (whatever earlier tests left), with the titles that the test added and without those
 * that it took away for that user.
 */
const expectedFirstFive = (baseline: string[], added: string[], gone: string[]) => {
    const titles = [...baseline, ...added]
    for (const title of gone) titles.splice(titles.indexOf(title), 1)
    return titles.sort(byBytes).slice(0, 5)
}

// The titles start with `!` and `#`, which sort before the letters and digits of the other tests' titles (by bytes);
// the expected lists come from each user's own list at the start, so notes that other tests left do not matter.
test('the First five list shows the first five titles in order and follows inserts, deletes and updates of another user', async ({ open }) => {
    const alice = await open('alice')
    const bob = await open('bob')
    const [aliceStart, bobStart] = [await allTitles(alice), await allTitles(bob)]
    await expect.poll(() => firstFive(alice)).toEqual(expectedFirstFive(aliceStart, [], []))
    const added: string[] = []
    for (const title of ['#1 five', '#2 five', '#3 five', '#4 five', '#5 five', '#6 five']) {
        await add(bob, title)
        await expect(rowWithTitle(bob, title)).toBeVisible()
        added.push(title)
    }
    await expect.poll(() => firstFive(alice)).toEqual(expectedFirstFive(aliceStart, added, []))

    // Bob adds a note that sorts first: it is in Alice's list, and a note can leave the list but stays in the full list.
    await add(bob, '! first of all')
    added.push('! first of all')
    await expect.poll(() => firstFive(alice)).toEqual(expectedFirstFive(aliceStart, added, []))
    await expect(rowWithTitle(alice, '#5 five')).toBeVisible()
    await expect.poll(() => firstFive(bob)).toEqual(expectedFirstFive(bobStart, added, []))

    // A delete inside the list brings the next note in.
    await rowWithTitle(bob, '#2 five').locator('[data-testid^="note-delete-"]').click()
    await expect.poll(() => firstFive(alice)).toEqual(expectedFirstFive(aliceStart, added, ['#2 five']))

    // An update that moves a note out of Alice's list: Bob makes it private, so Alice cannot read it.
    await rowWithTitle(bob, '#3 five').locator('[data-testid^="note-toggle-private-"]').click()
    await expect.poll(() => firstFive(alice)).toEqual(expectedFirstFive(aliceStart, added, ['#2 five', '#3 five']))
    await expect.poll(() => firstFive(bob)).toEqual(expectedFirstFive(bobStart, added, ['#2 five']))
})
