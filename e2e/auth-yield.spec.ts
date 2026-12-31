import { type Cookie, expect, type Page, test } from '@playwright/test'
import { contextList } from './contexts'
import { type HoldProxy, startHoldProxy } from './hold-proxy'
import { signIn } from './sign-in'

// G175: on web a sign-in must not wait behind a held refresh or sign-out of any tab. Every page of a test is in one
// browser context and loads through one proxy (e2e/hold-proxy.ts), so the pages have one origin: one lock manager, one
// channel and one cookie jar. Each wait is on an event of the proxy or a state of the DOM. Chromium only, as
// auth.spec.ts.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const contexts = contextList()
let proxy: HoldProxy | undefined

test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
    await proxy?.close()
    proxy = undefined
})

/** The value of the refresh cookie. */
function cookieValue(cookies: Cookie[]): string {
    const value = cookies.find((cookie) => cookie.name === '__Host-fb_refresh')?.value
    if (value === undefined) throw new Error('the jar has no refresh cookie')
    return value
}

/** In `page`: starts R3 with the cookie of the jar, which `window.aborter` can abort. `window.answer` is its status. */
async function startRefresh(page: Page): Promise<void> {
    await page.evaluate(() => {
        const own = window as unknown as { aborter: AbortController; answer: Promise<number> }
        own.aborter = new AbortController()
        own.answer = fetch('/api/auth/refresh', {
            method: 'POST',
            credentials: 'include',
            headers: { 'content-type': 'application/json' },
            body: '{}',
            signal: own.aborter.signal,
        }).then(
            (response) => response.status,
            () => 0
        )
    })
}

test('a fetch that the page aborts drops its late answer and its Set-Cookie', async ({ browser }) => {
    proxy = await startHoldProxy(port)
    const context = await contexts.newContext(browser)
    const page = await context.newPage()
    await signIn(page, 'alice', proxy.url)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    const before = cookieValue(await context.cookies())

    const held = proxy.delayNext('POST', '/api/auth/refresh')
    await startRefresh(page)
    // The server answered: it rotated the cookie, and the new one is in the answer that the proxy holds.
    await held.arrived
    await page.evaluate(() => (window as unknown as { aborter: AbortController }).aborter.abort())
    await held.aborted
    held.release()
    expect(cookieValue(await context.cookies())).toBe(before)

    // The positive control: an answer that the page does not abort sets the cookie.
    const taken = proxy.delayNext('POST', '/api/auth/refresh')
    await startRefresh(page)
    await taken.arrived
    taken.release()
    expect(await page.evaluate(() => (window as unknown as { answer: Promise<number> }).answer)).toBe(200)
    expect(cookieValue(await context.cookies())).not.toBe(before)
})
