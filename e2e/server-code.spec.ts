import { expect, type Page, test } from '@playwright/test'
import { signIn, type UserName } from './sign-in'

// The server code of the example (example/packages/notes/server/index.ts; spec 16.3): the `before` hook trims the title and rejects an
// empty one with `field: 'title'`, and the `beforeCommit` hook keeps the note count of the author. The tests share the
// server of the other files of the suite, so each one uses its own titles and reads a count before it changes it.

const open = async (page: Page, user: UserName) => {
    await signIn(page, user)
    await expect(page.getByTestId('notes-count')).toBeVisible()
}

const add = async (page: Page, title: string) => {
    await page.getByTestId('note-title-input').fill(title)
    await page.getByTestId('note-add').click()
}

// The raw text of each row's title: a stored title with spaces must not pass as a trimmed one.
const rawTitles = (page: Page) =>
    page.locator('[data-testid^="note-row-"] [data-testid^="note-title-"]').evaluateAll((elements) => elements.map((element) => element.textContent ?? ''))

test('an empty title shows the field error of the server on the form', async ({ page }) => {
    await open(page, 'alice')
    const before = (await page.getByTestId('notes-count').textContent()) ?? ''
    await add(page, '   ')
    const fieldError = page.getByTestId('note-title-error')
    await expect(fieldError).toHaveText('A note needs a title')
    await expect(fieldError).toHaveAttribute('role', 'alert')
    await expect(page.getByTestId('note-title-input')).toHaveAttribute('aria-invalid', 'true')
    // The error of the field is on the field, not on the line of the other errors.
    await expect(page.getByTestId('note-error')).toHaveCount(0)
    await expect(page.getByTestId('notes-count')).toHaveText(before)
    await expect.poll(async () => (await rawTitles(page)).filter((title) => title.trim() === '')).toEqual([])
    // A good title clears the error of the field.
    await add(page, 'Server code note one')
    await expect(page.locator('[data-testid^="note-row-"]', { hasText: 'Server code note one' })).toBeVisible()
    await expect(fieldError).toHaveCount(0)
    await expect(page.getByTestId('note-title-input')).not.toHaveAttribute('aria-invalid', 'true')
})

test('a title is stored trimmed and the author count follows the notes', async ({ page }) => {
    await open(page, 'alice')
    // The note is signed with the author row of the user: the page makes it when the user saves a name.
    await page.getByTestId('author-name').fill('Alice')
    await page.getByTestId('author-save').click()
    const count = page.getByTestId('author-note-count')
    await expect(count).toBeVisible()
    const before = Number((await count.textContent()) ?? 'NaN')
    expect(Number.isInteger(before)).toBe(true)
    await add(page, '  Server code note two  ')
    const title = page.locator('[data-testid^="note-row-"]', { hasText: 'Server code note two' }).locator('[data-testid^="note-title-"]')
    await expect.poll(() => title.evaluate((element) => element.textContent)).toBe('Server code note two')
    await expect(count).toHaveText(String(before + 1))
})
