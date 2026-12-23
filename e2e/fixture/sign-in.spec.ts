import { ann } from './example'
import { addNote, expect, noteRow, test } from './fixture'

// `signInPage(page, email)`: the refresh cookie of a session of the seeded user goes into the jar of the page's context,
// with no form. The web client refreshes with it at its start, so each page of the context opens signed in, and the
// two pages (two tabs) share the session and the synced data. The browser clock of the context is at the time of the
// server (`browserClock: 'server'`, the default): the seed clock of the example, 2026-01-01.
test('signInPage signs a page in by email, and a second page of the context is signed in too', async ({ page, server, signInPage }) => {
    const user = await signInPage(page, ann)
    expect(user.id).toMatch(/^[0-9A-Z]{26}$/)
    await page.goto('/')
    await expect(page.getByTestId('notes-count')).toHaveText('3')
    await expect(page.getByTestId('sign-in')).toHaveCount(0)
    const browserNow = await page.evaluate(() => Date.now())
    expect(Math.abs(browserNow - (await server.clock.now()))).toBeLessThan(60_000)

    const second = await page.context().newPage()
    await second.goto('/')
    await expect(second.getByTestId('notes-count')).toHaveText('3')
    await addNote(page, 'Written in the first tab')
    await expect(noteRow(second, 'Written in the first tab')).toBeVisible()
})

// After a sign-out the web client keeps a mark in localStorage, and while it is there it makes no refresh: a cookie would
// not sign the page in. signInPage refuses such a page with a clear message, instead of a page that stays signed out.
test('signInPage refuses a context that has the sign-out mark', async ({ page, signInPage }) => {
    await signInPage(page, ann)
    await page.goto('/')
    await expect(page.getByTestId('notes-count')).toBeVisible()
    await page.getByTestId('sign-out').click()
    await expect(page.getByTestId('sign-in')).toBeVisible()
    await expect.poll(() => page.evaluate(() => Object.keys(localStorage).some((key) => key.startsWith('ferrobase.signedOut.')))).toBe(true)
    await expect(signInPage(page, ann)).rejects.toThrow(/sign-out mark/)
})
