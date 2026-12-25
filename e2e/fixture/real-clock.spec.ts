import { ann, example } from './example'
import { addNote, expect, noteRow, test } from './fixture'

// `browserClock: 'real'`: signInPage leaves the browser clock, which is then far from the seed clock of the server
// (2026-01-01). The web client judges its access tokens on the server clock (the `iat` of each token), so the page signs
// in, syncs and writes with no renewal for each call: at most the refresh of the start and none after it.
test.use({ ferrobase: { ...example, browserClock: 'real' } })

const TITLE = 'with the real browser clock far from the server clock, a page signs in and makes no renewal storm'

test(TITLE, async ({ page, server, signInPage }) => {
    const refreshes: string[] = []
    page.on('request', (request) => {
        if (request.url().endsWith('/api/auth/refresh')) refreshes.push(request.url())
    })
    await signInPage(page, ann)
    await page.goto('/')
    await expect(page.getByTestId('notes-count')).toHaveText('3')
    const browserNow = await page.evaluate(() => Date.now())
    expect(Math.abs(browserNow - (await server.clock.now()))).toBeGreaterThan(24 * 3_600_000)
    await addNote(page, 'Written on the real clock')
    await expect(noteRow(page, 'Written on the real clock')).toBeVisible()
    expect(refreshes).toHaveLength(1)
})
