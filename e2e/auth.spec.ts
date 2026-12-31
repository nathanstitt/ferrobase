import { expect, type Page, test } from '@playwright/test'
import { contextList } from './contexts'
import { startProxy, type Proxy } from './proxy'
import { signIn, signInOnForm, userNamed } from './sign-in'

// The example signs in through `@ferrobase/client/auth` (1c spec 25, plan Task 18): the sign-in page, a session that a
// reload keeps with no token in the page's storage, a sign-out that reaches the other tabs, and a page of another
// origin that cannot use the refresh cookie (spec 28 "A browser test"). The tests run on Chromium only: WebKit refuses
// the `__Host-` cookie on `http://` (fact B14).

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const direct = `http://127.0.0.1:${port}`
const contexts = contextList()
let proxy: Proxy | undefined

test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
    await proxy?.close()
    proxy = undefined
})

/** The page errors and console errors of `page`. */
function errorsOf(page: Page): string[] {
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    return errors
}

const titleOf = (what: string) => `Auth ${what} ${test.info().testId} ${Date.now()}`
const rowWithTitle = (page: Page, title: string) => page.locator('[data-testid^="note-row-"]', { hasText: title })

async function addPrivate(page: Page, title: string) {
    await page.getByTestId('note-title-input').fill(title)
    await page.getByTestId('note-private-switch').click()
    await page.getByTestId('note-add').click()
    await expect(rowWithTitle(page, title)).toBeVisible()
    // The server has the write: the queue is empty again.
    await expect(page.getByTestId('queue-entries')).toHaveText('0')
}

test('a user signs in and sees the own notes', async ({ browser }) => {
    const alice = await (await contexts.newContext(browser)).newPage()
    const bob = await (await contexts.newContext(browser)).newPage()
    const errors = [errorsOf(alice), errorsOf(bob)]
    await signIn(alice, 'alice')
    await expect(alice.getByTestId('notes-count')).toBeVisible()
    await signIn(bob, 'bob')
    await expect(bob.getByTestId('notes-count')).toBeVisible()
    const [ofAlice, ofBob] = [titleOf('alice private'), titleOf('bob private')]
    await addPrivate(alice, ofAlice)
    await addPrivate(bob, ofBob)
    // Each page is of its own user: Bob's page shows his private note, and never Alice's.
    await expect(rowWithTitle(alice, ofBob)).toHaveCount(0)
    await expect(rowWithTitle(bob, ofAlice)).toHaveCount(0)
    expect(errors).toEqual([[], []])
})

test('a wrong password shows the error and no notes', async ({ browser }) => {
    const page = await (await contexts.newContext(browser)).newPage()
    await page.goto('/')
    await page.getByTestId('sign-in-name').fill(userNamed('alice').email)
    await page.getByTestId('sign-in-password').fill('not the password of alice')
    await page.getByTestId('sign-in-submit').click()
    await expect(page.getByTestId('sign-in-error')).toBeVisible()
    await expect(page.getByTestId('notes-count')).toHaveCount(0)
    // The positive control: the right password signs in.
    await signIn(page, 'alice')
    await expect(page.getByTestId('notes-count')).toBeVisible()
})

test('a reload keeps the session', async ({ browser }) => {
    const page = await (await contexts.newContext(browser)).newPage()
    const errors = errorsOf(page)
    await signIn(page, 'alice')
    const title = titleOf('kept')
    await addPrivate(page, title)
    await page.reload()
    await expect(rowWithTitle(page, title)).toBeVisible()
    await expect(page.getByTestId('sign-in')).toHaveCount(0)
    // No token in the page's storage: the refresh token is in the HttpOnly cookie, the access token in memory.
    // `localStorage` holds the id of the last user only.
    const stored = await page.evaluate(() => {
        const entries = (storage: Storage) => Array.from({ length: storage.length }, (_, index) => storage.key(index) ?? '').map((key) => [key, storage.getItem(key) ?? ''])
        return { local: entries(localStorage), session: entries(sessionStorage) }
    })
    expect(stored.session).toEqual([])
    expect(stored.local).toHaveLength(1)
    const [key, value] = stored.local[0] ?? []
    expect(key).toMatch(/^ferrobase\.user\.[0-9a-f]{16}$/)
    expect(value).toBe(userNamed('alice').id)
    const cookies = await page.context().cookies()
    expect(cookies.map((cookie) => [cookie.name, cookie.httpOnly, cookie.secure, cookie.sameSite])).toEqual([['__Host-fb_refresh', true, true, 'Strict']])
    expect(errors).toEqual([])
})

test('a sign-out and a sign-in of the same user in the same tab shows the app again', async ({ browser }) => {
    const page = await (await contexts.newContext(browser)).newPage()
    await signIn(page, 'alice')
    await expect(page.getByTestId('notes-count')).toBeVisible()
    await page.getByTestId('sign-out').click()
    await signInOnForm(page, 'alice')
    await expect(page.getByTestId('notes-count')).toBeVisible()
})

test('sign-out in one tab ends the other tab', async ({ browser }) => {
    const context = await contexts.newContext(browser)
    const first = await context.newPage()
    await signIn(first, 'alice')
    await expect(first.getByTestId('notes-count')).toBeVisible()
    // The second tab opens signed in: the browser has the cookie of the session.
    const second = await context.newPage()
    await second.goto('/')
    await expect(second.getByTestId('notes-count')).toBeVisible()
    // A value on `window` that a reload would lose.
    await second.evaluate(() => {
        ;(window as unknown as { notReloaded: boolean }).notReloaded = true
    })
    await first.getByTestId('sign-out').click()
    await expect(first.getByTestId('sign-in')).toBeVisible()
    // The server ended the session, and closed the socket of the second tab (4003): it shows the form with no reload.
    await expect(second.getByTestId('sign-in')).toBeVisible()
    await expect(second.getByTestId('notes-count')).toHaveCount(0)
    expect(await second.evaluate(() => (window as unknown as { notReloaded?: boolean }).notReloaded)).toBe(true)
})

/** In `page` (of the server's own origin): R3, then R9 with its access token. The session id and the ids of R9. */
async function sessionsOf(page: Page): Promise<{ session: string; access: string }> {
    return page.evaluate(async () => {
        const answer = await fetch('/api/auth/refresh', { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' })
        const body = (await answer.json()) as { accessToken: string; session: { id: string } }
        return { session: body.session.id, access: body.accessToken }
    })
}

async function listedSessions(page: Page, access: string): Promise<string[]> {
    return page.evaluate(async (bearer) => {
        const answer = await fetch('/api/auth/sessions', { headers: { authorization: `Bearer ${bearer}` } })
        const body = (await answer.json()) as { sessions: { id: string }[] }
        return body.sessions.map((session) => session.id)
    }, access)
}

test('a cross-site page cannot refresh', async ({ browser }) => {
    const context = await contexts.newContext(browser)
    const victim = await context.newPage()
    await signIn(victim, 'alice')
    await expect(victim.getByTestId('notes-count')).toBeVisible()
    const { session, access } = await sessionsOf(victim)
    const before = await listedSessions(victim, access)
    expect(before).toContain(session)
    const cookieOf = async () => (await context.cookies(direct)).find((cookie) => cookie.name === '__Host-fb_refresh')?.value
    const cookie = await cookieOf()
    expect(cookie).toMatch(/^fb_rt_/)

    // A page of another origin (the proxy's port) in the same browser: the browser sends the cookie with its requests to
    // the server, as it would for a page of another site.
    proxy = await startProxy(port)
    const attacker = await context.newPage()
    await attacker.goto(`http://127.0.0.1:${proxy.port}/api/auth/config`)
    const refreshUrl = `${direct}/api/auth/refresh`
    const answers = attacker.waitForResponse((response) => response.url() === refreshUrl && response.request().method() === 'POST')
    // A form post into a frame of the page.
    await attacker.evaluate((url) => {
        const frame = document.createElement('iframe')
        frame.name = 'target'
        document.body.append(frame)
        const form = document.createElement('form')
        form.method = 'POST'
        form.action = url
        form.target = 'target'
        document.body.append(form)
        form.submit()
    }, refreshUrl)
    const formAnswer = await answers
    // A `fetch` with the cookie: a "simple" request, which the browser sends with no preflight.
    const fetched = attacker.waitForResponse((response) => response.url() === refreshUrl && response.request().method() === 'POST')
    await attacker.evaluate((url) => fetch(url, { method: 'POST', mode: 'no-cors', credentials: 'include', body: '{}' }).then(() => undefined), refreshUrl)
    const fetchAnswer = await fetched
    // The browser sent the cookie with the form: the server's checks refused it, not the browser. (Playwright shows only
    // the provisional headers of a `no-cors` fetch, with no cookie line, so the fetch has no such check.)
    expect((await formAnswer.request().allHeaders()).cookie).toContain('__Host-fb_refresh=')
    expect(formAnswer.status()).toBeGreaterThanOrEqual(400)
    expect(fetchAnswer.status()).toBeGreaterThanOrEqual(400)
    expect(formAnswer.headers()['set-cookie']).toBeUndefined()
    expect(fetchAnswer.headers()['set-cookie']).toBeUndefined()

    // The session is the same: not rotated (the cookie did not change) and not ended (R9 lists it with the same token).
    expect(await cookieOf()).toBe(cookie)
    expect(await listedSessions(victim, access)).toEqual(before)
    // The positive control: the page of the server's own origin refreshes, and the session stays.
    expect((await sessionsOf(victim)).session).toBe(session)
})

// The review of Task 18, item 5: a page of another site, whose origin is not a loopback origin (`attacker.test`, which
// Chromium maps to 127.0.0.1). The browser sends no `SameSite=Strict` cookie with its requests, and it sends no JSON
// request to another origin without a CORS preflight, which the server does not allow. So a browser never brings such a
// request to the server's origin check: the Rust test `csrf_refresh` proves that check, with a JSON request and the
// cookie from a foreign origin. This test proves the two browser rules that come before it.
test('a page of another site sends no cookie and no JSON request', async ({ playwright }) => {
    const browser = await playwright.chromium.launch({ args: ['--host-resolver-rules=MAP attacker.test 127.0.0.1'] })
    try {
        const context = contexts.track(await browser.newContext({ baseURL: direct }))
        const victim = await context.newPage()
        await signIn(victim, 'alice')
        await expect(victim.getByTestId('notes-count')).toBeVisible()
        const { session, access } = await sessionsOf(victim)
        const before = await listedSessions(victim, access)
        const cookieOf = async () => (await context.cookies(direct)).find((cookie) => cookie.name === '__Host-fb_refresh')?.value
        const cookie = await cookieOf()
        expect(cookie).toMatch(/^fb_rt_/)

        proxy = await startProxy(port)
        const attacker = await context.newPage()
        await attacker.goto(`http://attacker.test:${proxy.port}/api/auth/config`)
        const refreshUrl = `${direct}/api/auth/refresh`
        // A form post: the browser sends it, with no cookie (another site), and the server refuses it.
        const answers = attacker.waitForResponse((response) => response.url() === refreshUrl && response.request().method() === 'POST')
        await attacker.evaluate((url) => {
            const frame = document.createElement('iframe')
            frame.name = 'target'
            document.body.append(frame)
            const form = document.createElement('form')
            form.method = 'POST'
            form.action = url
            form.target = 'target'
            document.body.append(form)
            form.submit()
        }, refreshUrl)
        const formAnswer = await answers
        expect((await formAnswer.request().allHeaders()).cookie ?? '').not.toContain('__Host-fb_refresh=')
        expect(formAnswer.status()).toBeGreaterThanOrEqual(400)
        expect(formAnswer.headers()['set-cookie']).toBeUndefined()
        // A JSON request with the cookie: the browser asks the server first (a preflight), and stops at its answer. The
        // POST gets no answer of the server (Playwright shows the request that the browser stopped, with no response).
        const posts: number[] = []
        attacker.on('response', (response) => {
            if (response.url() === refreshUrl && response.request().method() === 'POST') posts.push(response.status())
        })
        const outcome = await attacker.evaluate(
            (url) =>
                fetch(url, { method: 'POST', mode: 'cors', credentials: 'include', headers: { 'content-type': 'application/json' }, body: '{}' }).then(
                    (answer) => `answered ${answer.status}`,
                    (error: unknown) => `refused ${error instanceof TypeError}`
                ),
            refreshUrl
        )
        expect(outcome).toBe('refused true')
        expect(posts).toEqual([])
        // The session is the same: not rotated and not ended.
        expect(await cookieOf()).toBe(cookie)
        expect(await listedSessions(victim, access)).toEqual(before)
        // The positive control: the page of the server's own origin refreshes.
        expect((await sessionsOf(victim)).session).toBe(session)
    } finally {
        await contexts.closeAll()
        await browser.close()
    }
})
