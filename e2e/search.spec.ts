import { type BrowserContext, expect, type Page, test as base } from '@playwright/test'
import { contextList } from './contexts'
import { signIn, type UserName } from './sign-in'

interface Opened {
    page: Page
    errors: string[]
}

// As in notes.spec.ts: each test collects the page errors and console errors of the pages it opens, and the fixture
// asserts that the list is empty when the test ends, after it closed their contexts.
const test = base.extend<{ open: (user: UserName) => Promise<Page> }>({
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

const openPage = async (context: BrowserContext, user: UserName): Promise<Opened> => {
    const page = await context.newPage()
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
        else if (message.text().includes('[TanStack DB]')) errors.push(message.text())
    })
    await signIn(page, user)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    return { page, errors }
}

const add = async (page: Page, title: string, isPrivate = false) => {
    await page.getByTestId('note-title-input').fill(title)
    const switchRoot = page.getByTestId('note-private-switch')
    if ((await switchRoot.locator('input').isChecked()) !== isPrivate) await switchRoot.click()
    await page.getByTestId('note-add').click()
}

const rowWithTitle = (page: Page, title: string) => page.locator('[data-testid^="note-row-"]', { hasText: title })

// Renames the note of `page` whose title is `from`: the rename button of the row takes the text of the title input.
const rename = async (page: Page, from: string, to: string) => {
    await page.getByTestId('note-title-input').fill(to)
    await rowWithTitle(page, from).locator('[data-testid^="note-rename-"]').click()
    await expect(rowWithTitle(page, to)).toBeVisible()
}

// The word is in no other note of the run.
const WORD = 'quokkaword'

test('a_search_shows_the_readable_matches_and_follows_a_rename', async ({ open }) => {
    const alice = await open('alice')
    const bob = await open('bob')
    await add(alice, `Alice public ${WORD}`)
    await expect(rowWithTitle(alice, `Alice public ${WORD}`)).toBeVisible()
    await add(bob, `Bob private ${WORD}`, true)
    await expect(rowWithTitle(bob, `Bob private ${WORD}`)).toBeVisible()
    await add(bob, 'Bob public plain')
    await expect(rowWithTitle(bob, 'Bob public plain')).toBeVisible()
    await expect(rowWithTitle(alice, 'Bob public plain')).toBeVisible()

    const hits = alice.getByTestId('search-hit')
    await alice.getByTestId('search-box').fill(WORD)
    await expect(alice.getByTestId('search-results')).toHaveText(`Alice public ${WORD}`)
    await expect(hits).toHaveCount(1)

    // A change of the indexed field moves Bob's public note into Alice's results, and out again.
    await rename(bob, 'Bob public plain', `Bob public ${WORD}`)
    await expect(hits).toHaveCount(2)
    await expect(hits.filter({ hasText: `Bob public ${WORD}` })).toHaveCount(1)
    await expect(hits.filter({ hasText: `Alice public ${WORD}` })).toHaveCount(1)
    await rename(bob, `Bob public ${WORD}`, 'Bob public plain')
    await expect(hits).toHaveCount(1)
    await expect(hits).toHaveText([`Alice public ${WORD}`])

    await alice.getByTestId('search-box').fill('')
    await expect(hits).toHaveCount(0)
})

test('a_refused_search_text_shows_on_the_page_and_the_rows_stay', async ({ open }) => {
    const alice = await open('alice')
    const word = 'wombatword'
    await add(alice, `Alice ${word}`)
    await expect(rowWithTitle(alice, `Alice ${word}`)).toBeVisible()
    const hits = alice.getByTestId('search-hit')
    await alice.getByTestId('search-box').fill(word)
    await expect(hits).toHaveText([`Alice ${word}`])
    // 257 bytes: the client refuses the text before it sends a frame.
    await alice.getByTestId('search-box').fill('x'.repeat(257))
    await expect(alice.getByTestId('search-error')).toHaveText('invalid search: the search text is longer than 256 bytes')
    await expect(hits).toHaveText([`Alice ${word}`])
    // The next good text clears the line.
    await alice.getByTestId('search-box').fill(`${word} alice`)
    await expect(alice.getByTestId('search-error')).toHaveCount(0)
    await expect(hits).toHaveText([`Alice ${word}`])
})
