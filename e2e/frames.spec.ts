import { createServer, type Server } from 'node:http'
import type { AddressInfo } from 'node:net'
import { type Browser, expect, type Page, test } from '@playwright/test'
import { contextList } from './contexts'
import { signIn } from './sign-in'

// A form page of the example in a frame of another site (plan G11, F6, F7): the page `/p/forms/<token>` of the example,
// whose frame function answers the list that `POST /api/notes/embeds` stored for the token. The host pages are the
// sites `embed.test` and `other.test`, other sites than the server's own. The browser enforces `frame-ancestors`; these
// tests prove what it does with the headers that the server sends.
//
// The host pages come from a small HTTP server of the test on 127.0.0.1, and the browser maps the two names to that
// address. A Playwright route would give the host page a public address, and Chromium then refuses each request of it
// to the loopback server (Private Network Access), the script too. In a real deployment the app server is not on the
// loopback address of the visitor, so that rule does not apply there.

const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const direct = `http://127.0.0.1:${port}`
const contexts = contextList()

const HOST_PAGE = '<!doctype html><title>host</title><div id="host"></div>'

let hostServer: Server | undefined
let hostPort = 0
let browser: Browser | undefined

test.beforeAll(async ({ playwright }) => {
    hostServer = createServer((_request, response) => {
        response.writeHead(200, { 'content-type': 'text/html; charset=utf-8' })
        response.end(HOST_PAGE)
    })
    await new Promise<void>((resolve) => hostServer?.listen(0, '127.0.0.1', resolve))
    hostPort = (hostServer.address() as AddressInfo).port
    browser = await playwright.chromium.launch({ args: ['--host-resolver-rules=MAP embed.test 127.0.0.1, MAP other.test 127.0.0.1'] })
})

test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
})

test.afterAll(async () => {
    await browser?.close()
    await new Promise<void>((resolve) => (hostServer === undefined ? resolve() : hostServer.close(() => resolve())))
})

/** The origin of the host site `name` (`embed.test` or `other.test`). */
const hostOrigin = (name: string) => `http://${name}:${hostPort}`

/** In `page` (of the server's own origin, signed in): an access token of the session, from the refresh answer. */
async function accessOf(page: Page): Promise<string> {
    return page.evaluate(async () => {
        const answer = await fetch('/api/auth/refresh', { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' })
        const body = (await answer.json()) as { accessToken: string }
        return body.accessToken
    })
}

/** A context of the browser that knows the host sites, and a page of it with alice signed in on the server's own origin. */
async function signedIn(): Promise<Page> {
    if (browser === undefined) throw new Error('no browser')
    const context = await contexts.newContext(browser)
    const own = await context.newPage()
    await signIn(own, 'alice', direct)
    await expect(own.getByTestId('notes-count')).toBeVisible()
    return own
}

/** Stores the frame list `origins` of the form `token`, through the private route, as alice. */
async function embed(own: Page, token: string, origins: 'any' | string[]): Promise<void> {
    const access = await accessOf(own)
    const status = await own.evaluate(
        async ({ token, origins, access }) => {
            const answer = await fetch('/api/notes/embeds', {
                method: 'POST',
                headers: { 'content-type': 'application/json', authorization: `Bearer ${access}` },
                body: JSON.stringify({ token, origins }),
            })
            return answer.status
        },
        { token, origins, access }
    )
    expect(status).toBe(200)
}

/** Opens the host page `origin` in a new page of `own`'s context and loads the embed script of the server into it. */
async function hostPage(own: Page, origin: string): Promise<Page> {
    const host = await own.context().newPage()
    await host.goto(`${origin}/`)
    await host.addScriptTag({ url: `${direct}/forms-embed.js` })
    await host.waitForFunction(() => typeof (globalThis as { ferrobaseEmbed?: unknown }).ferrobaseEmbed === 'function')
    return host
}

/** Calls `ferrobaseEmbed` of the host page with the form page of `token`. */
async function embedFrame(host: Page, token: string): Promise<void> {
    await host.evaluate(
        (url) => {
            const container = document.getElementById('host')
            if (container === null) throw new Error('no host container')
            ;(globalThis as unknown as { ferrobaseEmbed(container: Element, url: string): HTMLIFrameElement }).ferrobaseEmbed(container, url)
        },
        `${direct}/p/forms/${token}`
    )
}

const tokenOf = () => `form-${test.info().testId}`

test('a_page_of_another_site_frames_an_allowed_form_sizes_it_and_gets_the_submit', async () => {
    const own = await signedIn()
    const token = tokenOf()
    await embed(own, token, [hostOrigin('embed.test')])
    const host = await hostPage(own, hostOrigin('embed.test'))
    const formUrl = `${direct}/p/forms/${token}`
    const navigation = host.waitForResponse((response) => response.url() === formUrl && response.request().resourceType() === 'document')
    await embedFrame(host, token)
    const answer = await navigation
    const csp = answer.headers()['content-security-policy'] ?? ''
    expect(csp.split('; ').filter((part) => part.startsWith('frame-ancestors '))).toEqual([`frame-ancestors ${hostOrigin('embed.test')}`])
    expect(answer.headers()['x-frame-options']).toBeUndefined()
    // F6: the frame of another site runs with no session. This does not prove `SameSite=Strict`: a browser does not send
    // a `Lax` cookie with a cross-site frame either. `csrf::refresh_cookie_attributes` pins `Strict`.
    expect((await answer.request().allHeaders()).cookie ?? '').not.toContain('__Host-fb_refresh=')

    const frame = host.frameLocator('iframe')
    await expect(frame.getByTestId('embed-form')).toBeVisible()
    // The height message sized the frame: the data attribute is the height that the frame has, not the default.
    const iframe = host.locator('iframe')
    await expect(iframe).toHaveAttribute('data-height', /^[1-9][0-9]*$/)
    const sized = await iframe.evaluate((element: HTMLIFrameElement) => ({ data: element.dataset.height, offset: element.offsetHeight }))
    expect(Number(sized.data)).toBe(sized.offset)
    expect(sized.offset).not.toBe(150)

    const submitted = host.evaluate(
        () =>
            new Promise<unknown>((resolve) => {
                document.getElementById('host')?.addEventListener('ferrobase-form-submitted', (event) => resolve((event as CustomEvent).detail), { once: true })
            })
    )
    await frame.getByTestId('embed-name').fill('Ada')
    await frame.getByTestId('embed-submit').click()
    expect(await submitted).toEqual({ type: 'ferrobase-form-submitted', token })
})

test('a_page_of_an_unlisted_site_cannot_frame_the_form', async () => {
    const own = await signedIn()
    const token = tokenOf()
    await embed(own, token, [hostOrigin('embed.test')])
    const host = await hostPage(own, hostOrigin('other.test'))
    const formUrl = `${direct}/p/forms/${token}`
    const navigation = host.waitForResponse((response) => response.url() === formUrl && response.request().resourceType() === 'document')
    const refusal = host.waitForEvent('console', (message) => message.text().includes('frame-ancestors'))
    await embedFrame(host, token)
    await expect.poll(() => host.frames().find((frame) => frame !== host.mainFrame())?.url() ?? '').toMatch(/^chrome-error:\/\//)
    await refusal
    await expect(host.frameLocator('iframe').getByTestId('embed-form')).toHaveCount(0)
    // The server sent the list of the token: the browser, not the server, refused the frame of other.test.
    const answer = await navigation
    const csp = answer.headers()['content-security-policy'] ?? ''
    expect(csp.split('; ').filter((part) => part.startsWith('frame-ancestors '))).toEqual([`frame-ancestors ${hostOrigin('embed.test')}`])
    expect(answer.headers()['x-frame-options']).toBeUndefined()
})
