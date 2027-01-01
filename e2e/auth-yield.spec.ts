import { type Browser, type BrowserContext, type Cookie, expect, type Page, test } from '@playwright/test'
import { contextList } from './contexts'
import { type HeldRequest, type HoldProxy, startHoldProxy } from './hold-proxy'
import { signIn, signInOnForm, submitSignInForm } from './sign-in'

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
 * A context whose pages get Playwright's clock, stopped: no timer of a page fires, so no time limit of the client ends a
 * request that the proxy holds, and no steal takes its lock. Only an abort does. The clock is of the whole context. It
 * stops before the first page exists, at the time of its install: each page starts at that time, so the stop is never
 * in the past of a page.
 */
async function contextWithStoppedClock(browser: Browser): Promise<BrowserContext> {
    const context = await contexts.newContext(browser)
    const time = Date.now()
    await context.clock.install({ time })
    await context.clock.pauseAt(time)
    return context
}

test('same tab: a sign-in during a held sign-out-all leaves at once and the app shows', async ({ browser }) => {
    const proxied = await start()
    const context = await contextWithStoppedClock(browser)
    const a = await signedInPage(context, proxied)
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
    const context = await contextWithStoppedClock(browser)
    const b = await formPage(context, proxied)
    const a = await signedInPage(context, proxied)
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
    const context = await contextWithStoppedClock(browser)
    const c = await formPage(context, proxied)
    const b = await signedInPage(context, proxied)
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
    const context = await contextWithStoppedClock(browser)
    const b = await formPage(context, proxied)
    await (await signedInPage(context, proxied)).close()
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
    const context = await contextWithStoppedClock(browser)
    const b = await formPage(context, proxied)
    const a = await signedInPage(context, proxied)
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

/**
 * Makes each page of `context` record in `window.sawWaiting` whether it ever showed `sign-in-waiting`. Each node is
 * checked when the page adds it, so a text that shows for one task only is seen too.
 */
async function watchWaiting(context: BrowserContext): Promise<void> {
    await context.addInitScript(() => {
        const own = window as unknown as { sawWaiting: boolean }
        own.sawWaiting = false
        const isWaiting = (node: Node) =>
            node instanceof Element && (node.matches('[data-testid="sign-in-waiting"]') || node.querySelector('[data-testid="sign-in-waiting"]') !== null)
        new MutationObserver((records) => {
            if (records.some((record) => Array.from(record.addedNodes).some(isWaiting))) own.sawWaiting = true
        }).observe(document, { childList: true, subtree: true })
    })
}

const sawWaiting = (page: Page) => page.evaluate(() => (window as unknown as { sawWaiting: boolean }).sawWaiting)

test('a sign-in with a free lock never shows that it waits', async ({ browser }) => {
    const context = await contexts.newContext(browser)
    await watchWaiting(context)
    const page = await context.newPage()
    await signIn(page, 'alice')
    await expect(page.getByTestId('notes-count')).toBeVisible()
    expect(await sawWaiting(page)).toBe(false)
})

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

// A CDP freeze stops the scripts of the page, but Chromium still gives it the messages of a BroadcastChannel: the
// frozen holder hears the yield and aborts its request, with no steal.
test('a holder in a frozen tab gives way: the yield reaches it', async ({ browser }) => {
    const proxied = await start()
    const { a, b, held } = await heldRefresh(await contexts.newContext(browser), proxied)
    await freeze(a)
    await signInOnForm(b, 'alice')
    await held.aborted
    await expect(b.getByTestId('notes-count')).toBeVisible()
})

/**
 * A tab A that holds REFRESH_LOCK ('ferrobase-refresh') and does not give way: in it a script outside the client holds
 * the lock and sends R3 with the cookie, and it does not read the yield channel. So the sign-in can only take the lock
 * with the steal, after the 2 s of the client's own timer. `window.rawSession` gets the session id of the answer of R3.
 * The proxy holds that R3 with `hold`. Tab B shows the sign-in form; the browser has a session.
 */
async function rawHolder(context: BrowserContext, proxied: HoldProxy, hold: 'holdNext' | 'delayNext'): Promise<{ a: Page; b: Page; held: HeldRequest }> {
    const b = await formPage(context, proxied)
    await (await signedInPage(context, proxied)).close()
    const a = await openPage(context, proxied)
    await expect(a.getByTestId('notes-count')).toBeVisible()
    const held = proxied[hold]('POST', '/api/auth/refresh')
    await a.evaluate(() => {
        const own = window as unknown as { rawSession: Promise<string | undefined> }
        own.rawSession = new Promise((resolve) => {
            navigator.locks
                .request('ferrobase-refresh', async () => {
                    const answer = await fetch('/api/auth/refresh', { method: 'POST', credentials: 'include', headers: { 'content-type': 'application/json' }, body: '{}' })
                    resolve(((await answer.json()) as { session?: { id: string } }).session?.id)
                })
                // The steal ends the lock request with an AbortError; the fetch goes on.
                .catch(() => undefined)
        })
    })
    await held.arrived
    return { a, b, held }
}

test('a holder that does not give way loses the lock after 2 s, and the page shows that the sign-in waits', async ({ browser }) => {
    const proxied = await start()
    const context = await contexts.newContext(browser)
    await watchWaiting(context)
    const { b } = await rawHolder(context, proxied, 'holdNext')
    await submitSignInForm(b, 'alice')
    await expect(b.getByTestId('sign-in-waiting')).toBeVisible()
    await expect(b.getByTestId('notes-count')).toBeVisible()
    // The positive control of `watchWaiting`.
    expect(await sawWaiting(b)).toBe(true)
})

// Limit A: a holder that does not give way cannot abort. The late answer of its R3 sets the cookie of the session before
// again, and the next refresh of the page gives that session, of the same user.
test('limit A pin: the late answer of a holder after the steal sets the cookie of the session before', async ({ browser }) => {
    const proxied = await start()
    const context = await contexts.newContext(browser)
    const { a, b, held } = await rawHolder(context, proxied, 'delayNext')
    const session = await sessionOfSignIn(b)
    await expect(b.getByTestId('notes-count')).toBeVisible()
    const signedInCookie = cookieValue(await context.cookies())
    held.release()
    const before = await a.evaluate(() => (window as unknown as { rawSession: Promise<string | undefined> }).rawSession)
    await expect.poll(async () => cookieValue(await context.cookies())).not.toBe(signedInCookie)
    expect(before).toEqual(expect.any(String))
    expect(before).not.toBe(session)
    await b.reload()
    await expect(b.getByTestId('notes-count')).toBeVisible()
    expect(await refreshIn(b)).toEqual({ status: 200, session: before })
})

// Limit B: an abort does not reach a request that is already on its way to the server.
test('limit B pin: an aborted R5 that reaches the server after the sign-in ends the new session', async ({ browser }) => {
    const proxied = await start()
    const context = await contextWithStoppedClock(browser)
    const b = await formPage(context, proxied)
    const a = await signedInPage(context, proxied)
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

// G186: the other order. The sign-out-all must not wait: the sign-out in front of it ends the session that it needs.
test("a sign-out-all behind another tab's held sign-out ends every session", async ({ browser }) => {
    const proxied = await start()
    const context = await contextWithStoppedClock(browser)
    const a = await signedInPage(context, proxied)
    const b = await openPage(context, proxied)
    await expect(b.getByTestId('notes-count')).toBeVisible()
    // The second device of alice, with a session of its own.
    const c = await signedInPage(await contexts.newContext(browser), proxied)
    const held = proxied.holdNext('POST', '/api/auth/sign-out')
    await a.getByTestId('sign-out').click()
    await held.arrived
    await b.getByTestId('sign-out-all').click()
    await expect.poll(() => proxied.answers('/api/auth/sign-out-all')).toEqual([204])
    await held.aborted
    expect((await refreshIn(c)).status).toBe(401)
})
