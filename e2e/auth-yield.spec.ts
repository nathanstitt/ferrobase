import { type Browser, type BrowserContext, type Cookie, expect, type Page, test } from '@playwright/test'
import { contextList } from './contexts'
import { type HeldRequest, type HoldProxy, startHoldProxy } from './hold-proxy'
import { signIn, signInOnForm } from './sign-in'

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

/** A new page of `context` through the proxy, with no wait for what it shows. */
async function openPage(context: BrowserContext, proxied: HoldProxy): Promise<Page> {
    const page = await context.newPage()
    await page.goto(`${proxied.url}/`)
    return page
}

/**
 * A page that shows the sign-in form. Open it while the browser has no session: a page that opens later shows the notes
 * of the last user, and no form.
 */
async function formPage(context: BrowserContext, proxied: HoldProxy): Promise<Page> {
    const page = await openPage(context, proxied)
    await expect(page.getByTestId('sign-in')).toBeVisible()
    return page
}

/** A new page of `context` with a session of alice. */
async function signedInPage(context: BrowserContext, proxied: HoldProxy): Promise<Page> {
    const page = await context.newPage()
    await signIn(page, 'alice', proxied.url)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    return page
}

/** Signs alice in with the form of `page`. The id of the new session. */
async function sessionOfSignIn(page: Page): Promise<string> {
    const [response] = await Promise.all([page.waitForResponse('**/api/auth/sign-in'), signInOnForm(page, 'alice')])
    return ((await response.json()) as { session: { id: string } }).session.id
}

/** In `page`: R3 with the cookie of the jar. The status, and the session id of a good answer. */
async function refreshIn(page: Page): Promise<{ status: number; session: string | undefined }> {
    return page.evaluate(async () => {
        const answer = await fetch('/api/auth/refresh', { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' })
        const body = (await answer.json()) as { session?: { id: string } }
        return { status: answer.status, session: body.session?.id }
    })
}

async function start(): Promise<HoldProxy> {
    proxy = await startHoldProxy(port)
    return proxy
}

/**
 * A context whose pages get Playwright's clock, so that `stopClock` can stop their timers. The clock is of the whole
 * context, and it must be there before the first page loads.
 */
async function contextWithClock(browser: Browser): Promise<BrowserContext> {
    const context = await contexts.newContext(browser)
    await context.clock.install()
    return context
}

/**
 * Stops the timers of each page of `context`, also of a page that loads later. Call it before the request that the proxy
 * holds starts: then no time limit of the client ends that request, and no steal takes its lock. Only an abort does.
 */
async function stopClock(context: BrowserContext): Promise<void> {
    // The clock stops at a time that is still to come for it.
    await context.clock.pauseAt(Date.now() + 1000)
}

test('same tab: a sign-in during a held sign-out-all leaves at once and the app shows', async ({ browser }) => {
    const proxied = await start()
    const context = await contextWithClock(browser)
    const a = await signedInPage(context, proxied)
    await stopClock(context)
    const held = proxied.holdNext('POST', '/api/auth/sign-out-all')
    await a.getByTestId('sign-out-all').click()
    await held.arrived
    const left = proxied.seen('POST', '/api/auth/sign-in')
    await signInOnForm(a, 'alice')
    await held.aborted
    await left
    await expect(a.getByTestId('notes-count')).toBeVisible()
})

test('other tab: a sign-in during a held sign-out-all of another tab leaves at once', async ({ browser }) => {
    const proxied = await start()
    const context = await contextWithClock(browser)
    const b = await formPage(context, proxied)
    const a = await signedInPage(context, proxied)
    await stopClock(context)
    const held = proxied.holdNext('POST', '/api/auth/sign-out-all')
    await a.getByTestId('sign-out-all').click()
    await held.arrived
    const left = proxied.seen('POST', '/api/auth/sign-in')
    await signInOnForm(b, 'alice')
    await held.aborted
    await left
    await expect(b.getByTestId('notes-count')).toBeVisible()
})

test('a sign-in during a held refresh and then a sign-out leaves at once', async ({ browser }) => {
    const proxied = await start()
    const context = await contextWithClock(browser)
    const c = await formPage(context, proxied)
    const b = await signedInPage(context, proxied)
    await stopClock(context)
    const held = proxied.holdNext('POST', '/api/auth/refresh')
    await openPage(context, proxied)
    await held.arrived
    // The server call of this sign-out waits for the lock that the refresh of the third tab holds.
    await b.getByTestId('sign-out-all').click()
    await expect(b.getByTestId('sign-in')).toBeVisible()
    await signInOnForm(c, 'alice')
    await held.aborted
    await expect(c.getByTestId('notes-count')).toBeVisible()
    expect(proxied.arrivals('/api/auth/sign-out-all')).toEqual([])
})

test('a late R3 answer of an aborted refresh does not change the new cookie', async ({ browser }) => {
    const proxied = await start()
    const context = await contextWithClock(browser)
    const b = await formPage(context, proxied)
    await (await signedInPage(context, proxied)).close()
    await stopClock(context)
    const held = proxied.delayNext('POST', '/api/auth/refresh')
    await openPage(context, proxied)
    await held.arrived
    const session = await sessionOfSignIn(b)
    await held.aborted
    const after = cookieValue(await context.cookies())
    held.release()
    expect(cookieValue(await context.cookies())).toBe(after)
    await b.reload()
    await expect(b.getByTestId('notes-count')).toBeVisible()
    expect(await refreshIn(b)).toEqual({ status: 200, session })
})

test('a late R5 answer of an aborted sign-out-all does not end the new session', async ({ browser }) => {
    const proxied = await start()
    const context = await contextWithClock(browser)
    const b = await formPage(context, proxied)
    const a = await signedInPage(context, proxied)
    await stopClock(context)
    // The server runs the sign-out: the old session ends. Its answer waits.
    const held = proxied.delayNext('POST', '/api/auth/sign-out-all')
    await a.getByTestId('sign-out-all').click()
    await held.arrived
    const session = await sessionOfSignIn(b)
    await held.aborted
    held.release()
    await b.reload()
    await expect(b.getByTestId('notes-count')).toBeVisible()
    expect(await refreshIn(b)).toEqual({ status: 200, session })
})

/** A tab A whose R3 the proxy holds, and a tab B with the sign-in form, in a browser with a session. */
async function heldRefresh(context: BrowserContext, proxied: HoldProxy): Promise<{ a: Page; b: Page; held: HeldRequest }> {
    const b = await formPage(context, proxied)
    await (await signedInPage(context, proxied)).close()
    const held = proxied.holdNext('POST', '/api/auth/refresh')
    const a = await openPage(context, proxied)
    await held.arrived
    return { a, b, held }
}

test('a holder in a closed tab does not hold the sign-in back', async ({ browser }) => {
    const proxied = await start()
    const { a, b } = await heldRefresh(await contexts.newContext(browser), proxied)
    await a.close()
    await signInOnForm(b, 'alice')
    await expect(b.getByTestId('notes-count')).toBeVisible()
})

/** Freezes the page, as Chromium does to a page in the background: its scripts stop, and it keeps its lock. */
async function freeze(page: Page): Promise<void> {
    const session = await page.context().newCDPSession(page)
    await session.send('Page.setWebLifecycleState', { state: 'frozen' })
}

test('a holder in a frozen tab does not hold the sign-in back', async ({ browser }) => {
    const proxied = await start()
    const { a, b } = await heldRefresh(await contexts.newContext(browser), proxied)
    await freeze(a)
    await signInOnForm(b, 'alice')
    await expect(b.getByTestId('notes-count')).toBeVisible()
})

// Limit A: a frozen holder cannot abort. The late answer of its R3 can set the cookie of the session before again.
test('limit A pin: the late answer of a frozen holder after the steal', async ({ browser }) => {
    const proxied = await start()
    const { a, b, held } = await heldRefresh(await contexts.newContext(browser), proxied)
    await freeze(a)
    await signInOnForm(b, 'alice')
    await expect(b.getByTestId('notes-count')).toBeVisible()
    const before = proxied.answers('/api/auth/refresh').length
    held.release()
    await expect.poll(() => proxied.answers('/api/auth/refresh').length).toBe(before + 1)
    await b.reload()
    // The same user, with the older session, or signed out. No other user is in this browser.
    await expect(b.getByTestId('notes-count').or(b.getByTestId('sign-in'))).toBeVisible()
})

// Limit B: an abort does not reach a request that is already on its way to the server.
test('limit B pin: an aborted R5 that reaches the server after the sign-in ends the new session', async ({ browser }) => {
    const proxied = await start()
    const context = await contextWithClock(browser)
    const b = await formPage(context, proxied)
    const a = await signedInPage(context, proxied)
    await stopClock(context)
    const held = proxied.holdNext('POST', '/api/auth/sign-out-all')
    await a.getByTestId('sign-out-all').click()
    await held.arrived
    await signInOnForm(b, 'alice')
    await expect(b.getByTestId('notes-count')).toBeVisible()
    await held.aborted
    expect(await held.deliverAfterAbort()).toBe(204)
    // It fails closed: the server closes the socket (4003), and the page shows the form.
    await expect(b.getByTestId('sign-in')).toBeVisible()
})

test("a sign-out behind another tab's held sign-out is sent and confirmed", async ({ browser }) => {
    const proxied = await start()
    const context = await contexts.newContext(browser)
    const a = await signedInPage(context, proxied)
    const b = await openPage(context, proxied)
    await expect(b.getByTestId('notes-count')).toBeVisible()
    const held = proxied.holdNext('POST', '/api/auth/sign-out-all')
    await a.getByTestId('sign-out-all').click()
    await held.arrived
    await b.getByTestId('sign-out').click()
    await expect(b.getByTestId('sign-in')).toBeVisible()
    held.fail()
    await expect.poll(() => proxied.answers('/api/auth/sign-out')).toEqual([204])
    // The jar still has a refresh token (the sign-out went with no cookie), and its session is ended.
    expect(cookieValue(await context.cookies())).toMatch(/^fb_rt_/)
    expect((await refreshIn(b)).status).toBe(401)
})
