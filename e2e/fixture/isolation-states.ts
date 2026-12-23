import type { BrowserContext, Page, TestInfo } from '@playwright/test'

// The browser states of the isolation guards (isolation.spec.ts): each one with how a test
// sets it on the built-in `page` and how a later test finds it. Each name, key and value is the guards' own, so that a
// write of the example app or of the fixture is never read as a leak.

/**
 * The page of the guards: a document of the server's origin that runs no app code (the 404 JSON answer of an API path
 * that does not exist). Not `/favicon.ico`: in Chromium, a navigation to it fails (net::ERR_ABORTED) while the context
 * has a route.
 */
export const GUARD_PATH = '/api/fbguard'
/** A path that the server does not serve with this text; a route of the context does. */
const ROUTE_PATH = '/fbguard-route'
const ROUTE_TEXT = 'fbguard routed'
/**
 * The script of the service worker; a route of the context serves it in the test that registers it. Its scope leaves
 * out GUARD_PATH, so the worker controls no page of the guards.
 */
const WORKER_PATH = '/fbguard-sw/sw.js'
const WORKER_SCOPE = '/fbguard-sw/'
const HEADER = 'x-fbguard'
const VIEWPORT = { width: 517, height: 419 }
const FAKE_TIME = new Date('2001-02-03T04:05:06Z')

/** One state: `set` leaves it in the context or the page; `present` is true while it is there. */
export interface GuardState {
    readonly name: string
    set(page: Page, context: BrowserContext): Promise<void>
    present(page: Page, context: BrowserContext): Promise<boolean>
}

/**
 * The states that need a document of the origin (the page is at GUARD_PATH). The order of `set` is the order of the
 * list: the route of the service worker script comes before the registration.
 */
export const pageStates: readonly GuardState[] = [
    {
        name: 'cookie',
        set: async (page) => {
            await page.evaluate(() => {
                document.cookie = 'fbguard=1; path=/; max-age=3600'
            })
        },
        present: async (page, context) => {
            const jar = (await context.cookies()).some((cookie) => cookie.name === 'fbguard')
            const doc = await page.evaluate(() => document.cookie.split('; ').includes('fbguard=1'))
            return jar || doc
        },
    },
    {
        name: 'localStorage',
        set: (page) => page.evaluate(() => localStorage.setItem('fbguard', '1')),
        present: (page) => page.evaluate(() => localStorage.getItem('fbguard') !== null),
    },
    {
        name: 'sessionStorage',
        set: (page) => page.evaluate(() => sessionStorage.setItem('fbguard', '1')),
        present: (page) => page.evaluate(() => sessionStorage.getItem('fbguard') !== null),
    },
    {
        name: 'IndexedDB',
        set: (page) =>
            page.evaluate(
                () =>
                    new Promise<void>((resolve, reject) => {
                        const open = indexedDB.open('fbguard', 1)
                        open.onupgradeneeded = () => open.result.createObjectStore('entries')
                        open.onerror = () => reject(open.error)
                        open.onsuccess = () => {
                            const db = open.result
                            const tx = db.transaction('entries', 'readwrite')
                            tx.objectStore('entries').put('1', 'mark')
                            tx.oncomplete = () => {
                                db.close()
                                resolve()
                            }
                            tx.onerror = () => reject(tx.error)
                        }
                    })
            ),
        present: (page) => page.evaluate(async () => (await indexedDB.databases()).some((db) => db.name === 'fbguard')),
    },
    {
        name: 'Cache Storage',
        set: (page) => page.evaluate(async () => (await caches.open('fbguard')).put('/fbguard-cached', new Response('1'))),
        present: (page) => page.evaluate(() => caches.has('fbguard')),
    },
    {
        name: 'service worker',
        set: async (page, context) => {
            await context.route(`**${WORKER_PATH}`, (route) =>
                route.fulfill({ contentType: 'text/javascript', body: 'self.addEventListener("install", () => self.skipWaiting())' })
            )
            await page.evaluate(
                async ({ path, scope }) => {
                    const registration = await navigator.serviceWorker.register(path, { scope })
                    const worker = registration.installing ?? registration.waiting ?? registration.active
                    if (worker === null || worker.state === 'activated') return
                    // A worker that fails to install or activate becomes `redundant` and never activates.
                    await new Promise<void>((resolve, reject) => {
                        const check = () => {
                            if (worker.state === 'activated') resolve()
                            if (worker.state === 'redundant') reject(new Error('the guard service worker became redundant'))
                        }
                        worker.addEventListener('statechange', check)
                        check()
                    })
                },
                { path: WORKER_PATH, scope: WORKER_SCOPE }
            )
        },
        present: (page) =>
            page.evaluate(async (path) => {
                const registrations = await navigator.serviceWorker.getRegistrations()
                return registrations.some((registration) => {
                    const worker = registration.active ?? registration.waiting ?? registration.installing
                    return worker !== null && new URL(worker.scriptURL).pathname === path
                })
            }, WORKER_PATH),
    },
    {
        name: 'permission',
        set: (_page, context) => context.grantPermissions(['geolocation']),
        present: (page) => page.evaluate(async () => (await navigator.permissions.query({ name: 'geolocation' })).state === 'granted'),
    },
    {
        name: 'viewport',
        set: (page) => page.setViewportSize(VIEWPORT),
        present: (page) => page.evaluate((size) => window.innerWidth === size.width && window.innerHeight === size.height, VIEWPORT),
    },
    {
        name: 'route',
        set: async (_page, context) => {
            await context.route(`**${ROUTE_PATH}`, (route) => route.fulfill({ contentType: 'text/plain', body: ROUTE_TEXT }))
        },
        present: (page) =>
            page.evaluate(async ({ path, text }) => (await (await fetch(path)).text()) === text, { path: ROUTE_PATH, text: ROUTE_TEXT }),
    },
    {
        name: 'init script',
        set: async (_page, context) => {
            await context.addInitScript(() => {
                Object.assign(window, { fbguardInit: true })
            })
        },
        // An init script runs at the next document, so the guards look after a navigation.
        present: (page) => page.evaluate(() => 'fbguardInit' in window),
    },
    {
        name: 'extra HTTP header',
        set: (_page, context) => context.setExtraHTTPHeaders({ [HEADER]: '1' }),
        present: async (page) => {
            const request = page.waitForRequest((candidate) => candidate.url().endsWith('/fbguard-header'))
            await page.evaluate(() => fetch('/fbguard-header').catch(() => undefined))
            return HEADER in (await (await request).allHeaders())
        },
    },
    {
        // A Playwright fake clock is state of the context (`page.clock` is `context.clock`).
        name: 'fake clock',
        set: (page) => page.clock.setFixedTime(FAKE_TIME),
        // A real clock is near the clock of Node; the fake one is in 2001. A clock that is installed at the real time is
        // the state `installed clock`.
        present: async (page) => Math.abs((await page.evaluate(() => Date.now())) - Date.now()) > 3_600_000,
    },
]

/**
 * A fake clock installed with no time (`clock.install()`): its time is the real one, so only its global shows it. The
 * init script of the clock of Playwright and Flashwright sets `globalThis.__pwClock` in each document (flashwright-core
 * lib/coreBundle.js, `_installIfNeeded`). A test sets this state on its own, before `fake clock`, so that its check
 * proves that the probe sees an installed clock with no fixed time.
 */
export const installedClockState: GuardState = {
    name: 'installed clock',
    set: (page) => page.clock.install(),
    present: (page) => page.evaluate(() => '__pwClock' in globalThis),
}

/**
 * Offline is its own state: while it is on, no navigation loads, so the guards read it on the document that the page
 * has (`navigator.onLine` needs none of the origin) and set it last.
 */
export const offlineState: GuardState = {
    name: 'offline',
    set: (_page, context) => context.setOffline(true),
    present: (page) => page.evaluate(() => !navigator.onLine),
}

/** The names of the states of `states` for which `present` is `want`. */
export async function statesWhere(states: readonly GuardState[], page: Page, want: boolean): Promise<string[]> {
    const names: string[] = []
    for (const state of states) {
        if ((await state.present(page, page.context())) === want) names.push(state.name)
    }
    return names
}

/**
 * The id of the Chromium browser context of `page` (CDP `Target.getTargetInfo`). Two tests whose pages have the same id
 * ran in one recycled context.
 */
export async function chromiumContextId(page: Page): Promise<string> {
    const session = await page.context().newCDPSession(page)
    try {
        const { targetInfo } = await session.send('Target.getTargetInfo')
        if (targetInfo.browserContextId === undefined) throw new Error('the page target has no browserContextId')
        return targetInfo.browserContextId
    } finally {
        await session.detach()
    }
}

/**
 * True when this run gives the built-in `page` a recycled context: Flashwright (its version names it) on Chromium with
 * `isolation: 'recycled'`, its default (`FLASHWRIGHT_ISOLATION=strict` or the option `strict` turns it off). Stock
 * Playwright has no option `isolation`.
 */
export function expectsRecycled(info: TestInfo, browserName: string): boolean {
    const use: Record<string, unknown> = { ...info.project.use }
    const isolation = use.isolation ?? (process.env.FLASHWRIGHT_ISOLATION === 'strict' ? 'strict' : 'recycled')
    return info.config.version.includes('flashwright') && browserName === 'chromium' && isolation === 'recycled'
}
