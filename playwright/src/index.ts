// `@ferrobase/playwright`: Playwright fixtures for the web e2e tests of a Ferrobase app. One `ferrobase test-server` for
// each worker (its own data directory, restored from the seed snapshot), put back at its seed before each test, from one
// web build of the run.
//
// This module imports only the types of `@playwright/test`. A package that is linked (`link:`) resolves its imports from
// its own path, so a runtime import would load a second Playwright beside the one of the app (or none); the fixtures go
// on the app's own `test` instead: `export const test = withFerrobase(base)`.
import { fileURLToPath } from 'node:url'
import { CLAIM_PATH, startServer, type TestServer, webSessionKeys } from '@ferrobase/client/testing'
import type {
    BrowserContext,
    BrowserContextOptions,
    Fixtures,
    Page,
    PlaywrightTestArgs,
    PlaywrightTestConfig,
    PlaywrightTestOptions,
    PlaywrightWorkerArgs,
    PlaywrightWorkerOptions,
    TestType,
} from '@playwright/test'
import { prebuiltFor } from './prebuilt.ts'

export type { TestServer } from '@ferrobase/client/testing'

/** When the worker's server goes back to its seed: before each test (default), at the first test of each file, or never. */
export type ResetMode = 'test' | 'file' | 'never'

/** The worker option `ferrobase`. */
export interface FerrobaseOptions {
    /** The app directory. Left out: `FERROBASE_APP`. */
    readonly app?: string
    /** The seed environment (`--env`). Left out: the setting `seed.env`, else `test`. */
    readonly env?: string
    /** Settings of the server, each one as `--set <key>=<value>`; a link template may start with `{origin}`. */
    readonly settings?: Readonly<Record<string, string>>
    /**
     * `true` makes the loopback address a trusted proxy (`startServer({ trustProxy: true })`), so that `fetchFrom` of the
     * server sets the client address of a request. Default `false`.
     */
    readonly trustProxy?: boolean
    /** When the server goes back to its seed. Default `test`. */
    readonly reset?: ResetMode
    /** The `ferrobase` binary. Left out: `FERROBASE_BIN`, else `ferrobase` on the PATH. */
    readonly binary?: string
    /**
     * The browser clock of the contexts of `signInPage` and `newContext`: `server` (default) sets it to the time of the
     * server (`syncBrowserClock`), so that the app shows the dates of the seed clock; `real` leaves it.
     */
    readonly browserClock?: BrowserClock
}

/** See `FerrobaseOptions.browserClock`. */
export type BrowserClock = 'server' | 'real'

/** The options of `servers.start`: each one is added to (`settings`) or replaces the value of the worker option. */
export interface ServerOptions {
    readonly env?: string
    readonly settings?: Readonly<Record<string, string>>
    /** `true` counts the auth throttles from the start; they are held by default. */
    readonly throttles?: boolean
    /** See `FerrobaseOptions.trustProxy`. */
    readonly trustProxy?: boolean
}

/** One console message or page error of a page of the test. */
export interface BrowserLogEntry {
    /** The console type (`log`, `error`, `warning`, ...), or `pageerror` for an uncaught error of the page. */
    readonly type: string
    readonly text: string
    /** The URL of the page. */
    readonly url: string
}

/** The console messages and page errors of the default page's context and of the contexts of `newContext()`. */
export interface BrowserLog {
    /** Each entry, the oldest first. */
    readonly entries: readonly BrowserLogEntry[]
    /** The entries of type `error` and `pageerror`. */
    errors(): BrowserLogEntry[]
}

/** The user of a page that `signInPage` signed in. */
export interface SignedInPage {
    readonly id: string
    /** An access token of the session (10 minutes), for a request that the test makes itself. */
    readonly token: string
}

/** The fixtures of a test. */
export interface FerrobaseTestFixtures {
    /** More servers in this test, from the same build, each with its own port and data; stopped at the end of the test. */
    servers: { start(options?: ServerOptions): Promise<TestServer> }
    /**
     * A new browser context with the `baseURL` and `contextOptions` of the project; closed at the end of the test. With
     * `ferrobase.browserClock: 'server'` (the default) its clock is at the time of the worker's server.
     */
    newContext(options?: BrowserContextOptions): Promise<BrowserContext>
    /**
     * Signs the context of `page` in as the user with `email`, with no form: the refresh cookie of a new session goes into
     * the cookie jar of the context (the cookie that auth code wrote), and the user id goes into localStorage as the last
     * user of the web client (`webSessionKeys(origin).user`, by an init script of the context). Call it before the page
     * opens the app (or reload): the web client refreshes with the cookie at its start, and each page of the context is
     * then signed in. It throws for a context with the sign-out mark of the web client. `server` is the worker's server
     * by default. The web client must use the page origin as its server URL. Chromium keeps the cookie (`Secure` on
     * `http://127.0.0.1`); WebKit is not supported. With `ferrobase.browserClock: 'server'` (the default) it sets the
     * browser clock of the context to the time of `server` (`syncBrowserClock`).
     */
    signInPage(page: Page, email: string, options?: { server?: TestServer }): Promise<SignedInPage>
    browserLog: BrowserLog
}

/** The fixtures of a worker. */
export interface FerrobaseWorkerFixtures {
    ferrobase: FerrobaseOptions
    /** The test server of this worker. `baseURL` is its URL. */
    server: TestServer
}

/** What the worker keeps for the reset before a test: its server, whether a test used it, and the file of the last test. */
interface WorkerState {
    server: TestServer
    used: boolean
    lastFile: string | undefined
}

/** The log of a test, with the call that adds the events of a context to it. */
interface LogState {
    log: BrowserLog
    watch(context: BrowserContext): void
}

interface InternalTestFixtures {
    _ferrobaseReset: void
    _ferrobaseLog: LogState
}

interface InternalWorkerFixtures {
    _ferrobaseWorker: WorkerState
}

type BaseTestArgs = PlaywrightTestArgs & PlaywrightTestOptions
type BaseWorkerArgs = PlaywrightWorkerArgs & PlaywrightWorkerOptions

/** The options of `startServer` for the worker option and the options of one start. */
function startOptions(ferrobase: FerrobaseOptions, options: ServerOptions = {}): Parameters<typeof startServer>[0] {
    const app = ferrobase.app ?? process.env.FERROBASE_APP
    if (app === undefined) throw new Error('@ferrobase/playwright: set the app in the option ferrobase.app, or FERROBASE_APP')
    const settings = { ...ferrobase.settings, ...options.settings }
    return {
        app,
        prebuilt: prebuiltFor(app),
        env: options.env ?? ferrobase.env,
        settings,
        throttles: options.throttles,
        trustProxy: options.trustProxy ?? ferrobase.trustProxy,
        binary: ferrobase.binary,
    }
}

/** Throws for a value of the worker option that is not one of its names: at the start of the worker, before a test. */
function checkOptions(ferrobase: FerrobaseOptions): void {
    const reset: unknown = ferrobase.reset ?? 'test'
    if (reset !== 'test' && reset !== 'file' && reset !== 'never') {
        throw new Error(`@ferrobase/playwright: ferrobase.reset is 'test', 'file' or 'never', not ${JSON.stringify(reset)}`)
    }
    const clock: unknown = ferrobase.browserClock ?? 'server'
    if (clock !== 'server' && clock !== 'real') {
        throw new Error(`@ferrobase/playwright: ferrobase.browserClock is 'server' or 'real', not ${JSON.stringify(clock)}`)
    }
}

/**
 * Sets the browser clock of `target` (a page, or a browser context) to the time of `server` now. The clock then runs on
 * from there; a later `server.clock.advance()` does not move it, and the browser is behind the server until the next
 * call. That is harmless for auth: the web client judges its tokens on the server clock.
 */
export async function syncBrowserClock(target: Page | BrowserContext, server: TestServer): Promise<void> {
    await target.clock.setSystemTime(await server.clock.now())
}

/** Whether the worker's server goes back to its seed before a test of `file`. A server that no test used is at its seed. */
function needsReset(mode: ResetMode, state: WorkerState, file: string): boolean {
    if (!state.used) return false
    if (mode === 'test') return true
    if (mode === 'file') return state.lastFile !== file
    return false
}

/** The fixtures; `withFerrobase` puts them on a `test`. */
export const ferrobaseFixtures: Fixtures<
    FerrobaseTestFixtures & InternalTestFixtures,
    FerrobaseWorkerFixtures & InternalWorkerFixtures,
    BaseTestArgs,
    BaseWorkerArgs
> = {
    ferrobase: [{}, { scope: 'worker', option: true }],
    _ferrobaseWorker: [
        async ({ ferrobase }, use) => {
            checkOptions(ferrobase)
            const server = await startServer(startOptions(ferrobase))
            try {
                await use({ server, used: false, lastFile: undefined })
            } finally {
                await server.stop()
            }
        },
        { scope: 'worker' },
    ],
    server: [async ({ _ferrobaseWorker }, use) => use(_ferrobaseWorker.server), { scope: 'worker' }],
    _ferrobaseReset: [
        async ({ _ferrobaseWorker: state, ferrobase }, use, testInfo) => {
            if (needsReset(ferrobase.reset ?? 'test', state, testInfo.file)) await state.server.reset()
            state.used = true
            state.lastFile = testInfo.file
            await use()
        },
        { auto: true },
    ],
    baseURL: async ({ server }, use) => use(server.url),
    servers: async ({ ferrobase }, use) => {
        const started: TestServer[] = []
        await use({
            async start(options) {
                const server = await startServer(startOptions(ferrobase, options))
                started.push(server)
                return server
            },
        })
        const stopped = await Promise.allSettled(started.map((server) => server.stop()))
        for (const result of stopped) if (result.status === 'rejected') throw result.reason
    },
    _ferrobaseLog: async ({ context }, use, testInfo) => {
        const entries: BrowserLogEntry[] = []
        const watch = (watched: BrowserContext) => {
            watched.on('console', (message) => {
                entries.push({ type: message.type(), text: message.text(), url: message.page()?.url() ?? '' })
            })
            watched.on('weberror', (error) => {
                entries.push({ type: 'pageerror', text: error.error().message, url: error.page()?.url() ?? '' })
            })
        }
        watch(context)
        const log: BrowserLog = { entries, errors: () => entries.filter((entry) => entry.type === 'error' || entry.type === 'pageerror') }
        await use({ log, watch })
        if (testInfo.status !== testInfo.expectedStatus && entries.length > 0) {
            const body = entries.map((entry) => `${entry.type}: ${entry.text} (${entry.url})`).join('\n')
            await testInfo.attach('browser log', { body, contentType: 'text/plain' })
        }
    },
    browserLog: async ({ _ferrobaseLog }, use) => use(_ferrobaseLog.log),
    newContext: async ({ browser, contextOptions, baseURL, _ferrobaseLog, ferrobase, server }, use) => {
        const made: BrowserContext[] = []
        await use(async (options) => {
            const context = await browser.newContext({ ...contextOptions, baseURL, ...options })
            made.push(context)
            _ferrobaseLog.watch(context)
            if ((ferrobase.browserClock ?? 'server') === 'server') await syncBrowserClock(context, server)
            return context
        })
        for (const context of made) await context.close()
    },
    signInPage: async ({ server, ferrobase }, use) => {
        await use(async (page, email, options) => {
            const target = options?.server ?? server
            const context = page.context()
            const origin = new URL(target.url).origin
            const keys = webSessionKeys(origin)
            const state = await context.storageState()
            const stored = state.origins.find((entry) => entry.origin === origin)?.localStorage ?? []
            if (stored.some((item) => item.name === keys.signedOut)) {
                throw new Error(
                    `signInPage: the context has the sign-out mark of the web client for ${origin} (a sign-out in this context); ` +
                        'the client makes no refresh while it is there. Use a new context, or sign in with the form.'
                )
            }
            // The session is made in Node, with the control token; the browser context gets only a single-use claim code,
            // so the token is never in a request of the browser (nor in its trace). The claim goes through the request of
            // the context, so that the cookie of the answer, which auth code wrote, lands in the context's own jar.
            const answer = await target.sessionClaim(email)
            const response = await context.request.post(new URL(CLAIM_PATH, target.url).href, {
                data: { code: answer.claim },
                failOnStatusCode: false,
            })
            if (!response.ok()) throw new Error(`signInPage: ${CLAIM_PATH} answered ${response.status()}: ${await response.text()}`)
            const name = (response.headers()['set-cookie'] ?? '').split('=')[0] ?? ''
            const kept = (await context.cookies(target.url)).some((cookie) => cookie.name === name)
            if (name === '' || !kept) {
                throw new Error(`signInPage: the browser did not keep the refresh cookie of ${origin} (WebKit is not supported)`)
            }
            // The web client refreshes with the cookie at its start only when localStorage names a last user. Each page
            // of the context that opens the origin gets the id, unless it has a user or the sign-out mark already.
            await context.addInitScript(
                ([where, userKey, signedOutKey, id]) => {
                    if (location.origin !== where) return
                    if (localStorage.getItem(signedOutKey) !== null || localStorage.getItem(userKey) !== null) return
                    localStorage.setItem(userKey, id)
                },
                [origin, keys.user, keys.signedOut, answer.id] as const
            )
            if ((ferrobase.browserClock ?? 'server') === 'server') await syncBrowserClock(context, target)
            return { id: answer.id, token: answer.token }
        })
    },
}

/**
 * The `test` of `@playwright/test` of the app with the fixtures of Ferrobase: `export const test = withFerrobase(base)`.
 * A `test` that the app extended already goes the other way: `base.extend(ferrobaseFixtures)`.
 */
export function withFerrobase(
    base: TestType<BaseTestArgs, BaseWorkerArgs>
): TestType<BaseTestArgs & FerrobaseTestFixtures, BaseWorkerArgs & FerrobaseWorkerFixtures> {
    // The type that a test sees leaves out the internal fixtures (`_ferrobase*`); they run all the same.
    return base.extend(ferrobaseFixtures)
}

/** The module of the global setup: it builds the web app one time for the run (unless `FERROBASE_PREBUILT` is set). */
const GLOBAL_SETUP = fileURLToPath(new URL('./global-setup.ts', import.meta.url))

/**
 * The config with the global setup of the package added (before a `globalSetup` of `config`). It calls no `defineConfig`:
 * the result is a plain config object.
 */
export function defineFerrobaseConfig<T = object, W = object>(
    config: PlaywrightTestConfig<T, W & { ferrobase: FerrobaseOptions }>
): PlaywrightTestConfig<T, W & { ferrobase: FerrobaseOptions }> {
    const own = config.globalSetup === undefined ? [] : [config.globalSetup].flat()
    return { ...config, globalSetup: [GLOBAL_SETUP, ...own] }
}
