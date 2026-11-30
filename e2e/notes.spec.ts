import { type Browser, expect, type Page, test as base } from '@playwright/test'

interface Opened {
    page: Page
    errors: string[]
}

// Each test collects the page errors and console errors of the pages it opens;
// the fixture asserts that the list is empty when the test ends.
const test = base.extend<{ open: (user: string) => Promise<Page> }>({
    open: async ({ browser }, use) => {
        const opened: Opened[] = []
        await use(async (user) => {
            const result = await openPage(browser, user)
            opened.push(result)
            return result.page
        })
        for (const { errors } of opened) expect(errors).toEqual([])
    },
})

const openPage = async (browser: Browser, user: string): Promise<Opened> => {
    const context = await browser.newContext()
    const page = await context.newPage()
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    await page.goto(`/?user=${user}`)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    return { page, errors }
}

const add = async (page: Page, title: string, isPrivate = false) => {
    await page.getByTestId('note-title-input').fill(title)
    if (isPrivate) await page.getByTestId('note-private-switch').click()
    await page.getByTestId('note-add').click()
}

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

test('a note with a blank title is rejected: the error shows and the row does not stay', async ({ open }) => {
    const alice = await open('alice')
    // The tests of this file run one after another in one worker, so no other test adds a row
    // that Alice sees while this one compares the count.
    const before = await alice.getByTestId('notes-count').textContent()
    await add(alice, '   ')
    await expect(alice.getByTestId('note-error')).toHaveText('A note needs a title')
    await expect(alice.getByTestId('notes-count')).toHaveText(before ?? '')
})

test('the hook trims the title', async ({ open }) => {
    const alice = await open('alice')
    const bob = await open('bob')
    await add(alice, '   Padded note four   ')
    const row = rowWithTitle(bob, 'Padded note four')
    await expect(row.locator('[data-testid^="note-title-"]')).toHaveText('Padded note four')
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

test('a reload shows the stored notes', async ({ open }) => {
    const alice = await open('alice')
    await add(alice, 'Note six stays')
    await expect(rowWithTitle(alice, 'Note six stays')).toBeVisible()
    await alice.reload()
    await expect(rowWithTitle(alice, 'Note six stays')).toBeVisible()
})
