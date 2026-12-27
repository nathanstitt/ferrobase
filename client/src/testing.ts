// `@ferrobase/client/testing`: the harness of the tests of an app. `startServer` runs `ferrobase test-server`, a child
// process of the test (the server is a Rust binary: no Node add-on is allowed), with a temporary data directory of its
// own, a clock that the test moves and the control routes below `/_test/`.
import { type ChildProcess, spawn } from 'node:child_process'
import { isIP } from 'node:net'
import { createInterface } from 'node:readline'
import { isSessionAnswer, type SessionAnswer, sessionAnswerProblem } from './auth/http.ts'
import { keysOf, signedOutKeyOf } from './auth/storage.ts'

/**
 * The localStorage keys of the web client (`createAuth({ url })`) for the server at `url`: `user` holds the id of the last
 * signed-in user, and `signedOut` is the mark of a local sign-out. At its start the web client refreshes with the cookie
 * only when `user` is there and `signedOut` is not, so a browser test that puts a session cookie into a context with no
 * form also puts the user id under `user` (`@ferrobase/playwright` does both).
 */
export function webSessionKeys(url: string): { readonly user: string; readonly signedOut: string } {
    const base = url.replace(/\/+$/, '')
    return { user: keysOf(base).user, signedOut: signedOutKeyOf(base) }
}

/** A running `ferrobase test-server`. */
export interface TestServer {
    /** The base URL of the server, `http://127.0.0.1:<port>`. */
    readonly url: string
    /**
     * The process id of the server, a child process of this process. A test of the harness checks with it that no server
     * outlives the process that started it.
     */
    readonly pid: number
    /**
     * The JS listeners of the app, by full name (`notes.hello`): `test-server` binds each one on `127.0.0.1` with a free
     * port, plain (no TLS). A test connects with `node:net`: `net.connect(server.listeners['notes.hello'])`.
     */
    readonly listeners: Readonly<Record<string, ListenerAddress>>
    /**
     * The seed of the server, when the app has a seed (else `undefined`): `day` is the UTC day `YYYY-MM-DD` of the seed
     * clock and `startMs` the time where `Date` of the seed starts (UTC noon of the day for `seed.clock` `today` or a day;
     * midnight of `2026-01-01` for `fixed`; the time of the start of the server for `now`); `utcOffsetMinutes` is
     * `seed.utcOffsetMinutes` (0 by default); `env` is the seed environment and `key` the key of the snapshot. The clock
     * of the server starts at `startMs`, except with `seed.clock` `now`: the clock is then the real time, also after a
     * `reset()`. A test anchors its expected dates on `seed`.
     */
    readonly seed?: SeedStart
    /**
     * The setup token of the server while no user is a superuser (else `undefined`): `POST /api/auth/setup` with it makes
     * the first superuser. It is the bare token, also when `auth.urls.setup` is set. After `reset()` it is the token of the
     * new database.
     */
    readonly setupToken?: string
    /**
     * Puts the server back at its start under the same URL: the seed snapshot (or an empty database), the clock at the seed
     * start (or the real time), a new setup token. Open sync sockets close with 1012. The result is the seed and the setup
     * token of the new database, which `seed` and `setupToken` give from then on. Each session of before the reset ends:
     * its access token and its refresh token are refused, so a test signs in again. `throttles: true` makes the new
     * database count the auth throttles (spec 14.2), `false` holds them; left out, they are as `startServer` set them
     * (held by default). A test of a limit resets with `{ throttles: true }`; the next `reset()` holds them again. A
     * `cron: 'held'` of `startServer` stays.
     */
    reset(options?: { throttles?: boolean }): Promise<ResetAnswer>
    /**
     * `fetch` of `path` against `url`. With `origin: true` the request has the app's own `Origin` (the server's URL), as a
     * page of the app sends it: a route that starts a session then answers with the refresh cookie (`Set-Cookie`). Note:
     * the `fetch` of Node sends `Sec-Fetch-Mode`, which marks a browser, so a start with no `origin` is refused with
     * `origin_refused`; a test of the native path sends its request with `node:http`.
     */
    fetch(path: string, init?: TestFetchInit): Promise<Response>
    /**
     * A `SignedIn` that acts as the session of `answer`, the session answer of an app route (`ctx.auth.sessions.start`):
     * its bearer is `answer.accessToken`. `refresh()` uses the refresh token of a native answer (R3); for a browser answer,
     * which has none, it rejects.
     */
    adopt(answer: SessionAnswer): AdoptedSession
    /**
     * `fetch` of `path` against `url`, as a request from the client `address` (an IPv4 or IPv6 address): it sends
     * `X-Forwarded-For: <address>`. Only for a server of `startServer({ trustProxy: true })`: the loopback address is then
     * the trusted proxy, so the server reads `X-Forwarded-For` of the test's own requests, and `ctx.client` is `address`.
     * Rejects, and sends nothing, when the server has no trusted proxy (it would ignore the header) or when `address` is no
     * IP address. An IPv6 zone (`fe80::1%eth0`) has no meaning to the server: it drops the zone, so `ctx.client.address`
     * has none. Do not use a zone.
     */
    fetchFrom(address: string, path: string, init?: RequestInit): Promise<Response>
    readonly jobs: {
        /**
         * Resolves when no schedule is due, no `yjs.onAppend` trigger is due, no job runs and nothing is due NOW at the
         * server's clock: a delayed job or a retry in backoff does not run (use `drain` for those). Rejects with
         * `job_end_failed` when the server could not store the end of a run.
         */
        idle(): Promise<void>
        /**
         * As `idle`, then moves the server's clock to each next queued job that is due within `withinMs` of the time of
         * the call (default 0, at most 30 days), and waits for its run. `now` is the time of the server at the end, and
         * `rounds` the count of the moves. Rejects with `drain_limit` after 1,000 moves. `drain_limit` counts moves of the
         * clock only: a job that enqueues itself with no delay makes `drain` and `idle` wait with no bound.
         */
        drain(options?: { withinMs?: number }): Promise<{ now: number; rounds: number }>
        /** The queued jobs in run order, at most 1,000; `more` is true when there are more. Running jobs are not queued. */
        list(): Promise<{ jobs: QueuedJob[]; more: boolean }>
    }
    readonly hooks: {
        /**
         * Resolves when no `after` run is running or due. A run that waits for a later retry does not hold it. The counts are
         * since the start or the last reset: `afterFailed`, the runs that failed at their last attempt, and `afterAttemptsFailed`, all the
         * failed attempts (the last attempts included).
         */
        settled(): Promise<HooksSettled>
    }
    readonly cron: {
        /**
         * Fires the schedule `name` of the package `packageName` one time, at the clock's time; its next run stays. It
         * resolves when the job is queued: `jobs.idle()` waits for its run. Rejects with `unknown_schedule` when the
         * package has no such schedule, and with `already_queued` when the run adds no job: a waiting job already has
         * the key `cron:<name>:<time>` of this run.
         */
        run(packageName: string, name: string): Promise<void>
    }
    readonly clock: {
        /**
         * Moves the clock of the server forward by `ms` (0 or more); the result is the time of the server now, in ms since
         * the Unix epoch. An access token ends after `auth.accessTokenSeconds` of this clock (600 by default): a move past
         * it ends the token, and its refresh token gives a new one. Channels and Yjs documents read this clock too: the
         * `at` of each `chmsg`, the publish limits, the delay of `yjs.onAppend`, and the times of parks, batches and
         * transfers. An append of `db.transaction` starts its `yjs.onAppend` delay a moment after the commit: to end that
         * delay, first wait for something that shows the append, for example its update on a connected document.
         */
        advance(ms: number): Promise<number>
        /**
         * The time of the server now, in ms since the Unix epoch. The browser clock does not follow it: a test that needs
         * the browser to agree calls `page.clock.setSystemTime(await server.clock.now())`.
         */
        now(): Promise<number>
    }
    /**
     * Makes a user (a role of `options.role`, `member` when absent) and a session of it, with the code of the auth service,
     * and gives its id and an access token. `fetch` is `server.fetch` with `Authorization: Bearer <token>`.
     */
    signIn(options?: { role?: string }): Promise<SignedIn>
    /**
     * A session of the user that has `email` (a user that a seed made, or any other user), with no password: the way into a
     * seeded user in a test that runs in Node. A test of a native app signs in with the password of the seed through the
     * app's own sign-in screen. `email` is an email, not a user id. The token is an access token of 10 minutes, with no
     * refresh token (as for `signIn`): a test that runs longer signs in again. Rejects with `not_found` when no user has the
     * email, and with `invalid_email` when the text is no email.
     */
    signInAs(email: string): Promise<SignedIn>
    /**
     * As `signInAs`, for a browser: the session also has a refresh token, which is only in `setCookie`, the `Set-Cookie`
     * value of the answer (`__Host-fb_refresh=...; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=...`, the cookie of a
     * browser sign-in). A Playwright test posts it into the cookie jar of its browser context; at its start the web client
     * refreshes the session with it. Rejects as `signInAs` does.
     */
    session(email: string, options: { cookie: true }): Promise<BrowserSession>
    /**
     * As `session(email, { cookie: true })`, but the cookie stays on the server: the answer has `claim`, a code that
     * `POST /_test/claim` with the body `{"code": claim}` (JSON, no control token) takes one time, within 30 s of the server
     * clock, for the `Set-Cookie` of this session. A browser context posts the code through its own `request`, so the cookie
     * lands in its jar and the control token is never in a request of the browser (nor in a Playwright trace).
     * `@ferrobase/playwright` does this in `signInPage`. Rejects as `signInAs` does.
     */
    sessionClaim(email: string): Promise<ClaimedSession>
    /**
     * The mails that the server captured (it sends none), the oldest first, only those to `to` and of `kind` when they are
     * given. The server keeps the last 1,000; `reset()` empties them. A mail of auth (an invite, a reset link) goes through a
     * queue after the request that caused it: with `settle` (the default `true`) the server first waits until that queue
     * is empty and no mail of it is in progress. The wait ends when the queue drains; it does not wait for a mail that no
     * request queued. `settle: false` reads at once. A mail of `mail.send` of server code (`kind` `app`) is there when
     * `mail.send` has answered; a bcc recipient of it is only in `recipients.bcc`, as the server never writes it in a
     * header. The list is empty when the server sends by SMTP.
     */
    mail(filter?: { to?: string; kind?: string; settle?: boolean }): Promise<CapturedMail[]>
    /**
     * The mails that auth did not send and that no error reports, the oldest first, with the filters and the settle of
     * `mail()` (the same answer of the server). `reason` is one of {@link DROP_REASONS}. A test checks here instead of
     * waiting for a mail that will not come. The server keeps the last 1,000; `reset()` empties them.
     */
    droppedMail(filter?: { to?: string; kind?: string; settle?: boolean }): Promise<DroppedMail[]>
    /** The pushes that the server captured (it sends none), the oldest first: the last 100. */
    push(): Promise<CapturedPush[]>
    /**
     * Numbers of the server now: `openSockets` is the sync sockets that are open, `droppedMails` the mails that auth
     * dropped since the start or the last reset (also those past the last 1,000 of `droppedMail()`).
     */
    stats(): Promise<{ openSockets: number; droppedMails: number }>
    /**
     * Reads and writes records with full authority, as server code does: validation, the constraints and the hooks of the
     * server code apply, the rules do not. `get` gives `null` for no record. `create` gives the stored record (a new id
     * when `data` has none). A refusal rejects with the code of the server (`invalid_row`, `not_found`, ...).
     */
    readonly records: {
        get(collection: string, id: string): Promise<StoredRecord | null>
        create(collection: string, data: Readonly<Record<string, unknown>>): Promise<StoredRecord>
        update(collection: string, id: string, data: Readonly<Record<string, unknown>>): Promise<StoredRecord>
        delete(collection: string, id: string): Promise<void>
    }
    /** Closes the stdin of the server and waits for its exit. The server removes its data directory at its end. */
    stop(): Promise<void>
}

/** The address of a JS listener of a `TestServer`. */
export interface ListenerAddress {
    readonly host: string
    readonly port: number
}

/** The `seed` of a `TestServer`. */
export interface SeedStart {
    readonly day: string
    readonly startMs: number
    /** `seed.utcOffsetMinutes`: the minutes that the seed's local midnight comes before UTC midnight, -840 to 840. */
    readonly utcOffsetMinutes: number
    readonly env: string
    readonly key: string
}

/** What `TestServer.reset` gives: the seed and the setup token of the new database, as the ready line has them. */
export interface ResetAnswer {
    readonly seed?: SeedStart
    readonly setupToken?: string
}

/** The most minutes of `seed.utcOffsetMinutes` either side of UTC. */
const MAX_UTC_OFFSET_MINUTES = 840

/** A user that `TestServer.signIn` made. */
export interface SignedIn {
    readonly id: string
    /** The access token of its session. */
    readonly token: string
    /** `fetch` of `path` against the server, as this user. */
    fetch(path: string, init?: RequestInit): Promise<Response>
    /** `TestServer.fetchFrom` as this user: the request has the bearer and `X-Forwarded-For: <address>`. */
    fetchFrom(address: string, path: string, init?: RequestInit): Promise<Response>
}

/** A session of `TestServer.session` with `cookie: true`. */
export interface BrowserSession extends SignedIn {
    /** The `Set-Cookie` value of the refresh token of the session. */
    readonly setCookie: string
}

/** A queued job of `TestServer.jobs.list`. */
export interface QueuedJob {
    readonly id: string
    readonly name: string
    readonly package: string
    /** The number of the next run: the `job.attempt` that its handler gets. */
    readonly attempt: number
    /** The time of the server's clock from which it can run, in ms since the Unix epoch. */
    readonly nextRunAt: number
    /** The key as stored: `<caller>\0<key>` for a job that another package enqueued. */
    readonly key: string | null
}

/** A session of `TestServer.sessionClaim`. */
export interface ClaimedSession extends SignedIn {
    /** The single-use code of `/_test/claim` for the refresh cookie of the session. */
    readonly claim: string
}

/** The path of the claim route of `TestServer.sessionClaim`. */
export const CLAIM_PATH = '/_test/claim'

/** A mail that the server captured. The fields after `replyTo` are those of a mail of server code that it has. */
export interface CapturedMail {
    /** The address; for a mail of server code, the first `to` address. */
    readonly to: string
    /** What the mail is for: `app` (server code), `invite`, `reset`, `verify`, `email_change`, ... */
    readonly kind: string
    readonly subject: string
    readonly text: string
    readonly html: string | null
    /** The link of a mail of auth (`auth.urls.*`), else `null`. */
    readonly link: string | null
    readonly replyTo: string | null
    readonly replyToName?: string
    /** The name that replaces the name of `mail.from`. */
    readonly fromName?: string
    readonly recipients?: { readonly to: CapturedAddress[]; readonly cc?: CapturedAddress[]; readonly bcc?: CapturedAddress[] }
    /** The headers of a mail of server code (`Auto-Submitted`, `X-Ferrobase-Origin` and the one app header, if any). */
    readonly headers?: Readonly<Record<string, string>>
    /** What each attachment is: its filename, its type, its size in bytes and the lower-hex SHA-256 of its content, never the content. */
    readonly attachments?: CapturedAttachment[]
}

/** A recipient of a `CapturedMail`. */
export interface CapturedAddress {
    readonly address: string
    readonly name?: string
}

/** An attachment of a `CapturedMail`: what it is, never its content. */
export interface CapturedAttachment {
    readonly name: string
    readonly type: string
    readonly bytes: number
    readonly sha256: string
}

/** A mail that auth did not send, and no error reports it. */
export interface DroppedMail {
    /** The address in its normal form (lower case), or `null` when the request named no valid one. */
    readonly to: string | null
    /** What the mail was for: `reset`, `otp`, `invite`, `verify`, `email_change`, ... */
    readonly kind: string
    readonly reason: DropReason
}

/**
 * Why auth did not send a mail:
 * - `throttled`: a limit of class M (spec 14.2); only when the throttles count.
 * - `unknown_target`: no user can take the mail. A password reset or a sign-in code for an address of no user, a request
 *   that named no valid address, or an email verification, an invite sent again or a manager's reset link (with `sendMail` and
 *   no `sendTo`) of a user with no address (`to` is `null` for all but the first). The route sends no mail, and its
 *   answer does not show it.
 * - `queue_full`: the mail queue of auth was full.
 * - `lookup_bound`: a sign-in code request got no task, because too many lookups ran at one time.
 * - `render_failed`: the mail templates did not render the mail.
 * - `failed`: the lookup of a password reset or a sign-in code request failed after the answer (a storage error or a failure of
 *   the random source).
 */
export const DROP_REASONS = ['throttled', 'unknown_target', 'queue_full', 'lookup_bound', 'render_failed', 'failed'] as const

/** One of {@link DROP_REASONS}. */
export type DropReason = (typeof DROP_REASONS)[number]

function isDropReason(value: unknown): value is DropReason {
    return DROP_REASONS.some((reason) => reason === value)
}

/** A push that the server captured: one device of one send. It holds no device token. */
export interface CapturedPush {
    /** The time of the send, on the clock of the server. */
    readonly at: number
    readonly device: string
    readonly user: string
    readonly platform: 'ios' | 'android'
    readonly environment: 'production' | 'sandbox'
    readonly bundle: string
    /** iOS: `{headers, body}`. Android: the FCM `message` with no `token`. */
    readonly payload: unknown
}

/** A record as the server stored it. */
export type StoredRecord = Readonly<Record<string, unknown>> & { readonly id: string }

/** The `init` of `TestServer.fetch`: `origin: true` adds the app's own `Origin`. */
export type TestFetchInit = RequestInit & { origin?: boolean }

/** The session of an answer that `TestServer.adopt` took. */
export interface AdoptedSession extends SignedIn {
    /** The session answer. */
    readonly answer: SessionAnswer
    /** R3 with the refresh token of the answer: the next session, adopted. Rejects when the answer has no refresh token. */
    refresh(): Promise<AdoptedSession>
}

// A test run must not leave a server behind. SIGTERM is its orderly stop: the server closes its database and removes its
// temporary data directory (SIGKILL would leave the directory).
const running = new Set<ChildProcess>()
process.on('exit', () => {
    for (const child of running) child.kill('SIGTERM')
})

/** How the child ended. */
interface Exit {
    code: number | null
    signal: NodeJS.Signals | null
}

/** The end of the stderr that `launch` keeps, for the message of a failure. */
const STDERR_TAIL = 8192

function isReady(event: unknown): event is { event: 'ready'; url: string } {
    return (
        typeof event === 'object' &&
        event !== null &&
        'event' in event &&
        event.event === 'ready' &&
        'url' in event &&
        typeof event.url === 'string'
    )
}

/** The host of each JS listener of `test-server`: it binds each one on the IPv4 loopback address. */
const LISTENER_HOST = '127.0.0.1'

/**
 * The JS listeners of a ready line (`"listeners": {"<package>.<name>": port}`), each on `LISTENER_HOST`; an empty map
 * when the line has none. A value that is not a map of names to ports throws: the harness does not guess a port.
 */
function listenersOf(event: object): Record<string, ListenerAddress> {
    if (!('listeners' in event) || event.listeners === undefined) return {}
    const given = event.listeners
    if (typeof given !== 'object' || given === null || Array.isArray(given)) {
        throw new Error(`the ready line has listeners that are not a map: ${JSON.stringify(given)}`)
    }
    const listeners: Record<string, ListenerAddress> = {}
    for (const [name, port] of Object.entries(given)) {
        if (typeof port !== 'number' || !Number.isInteger(port) || port < 1 || port > 65535) {
            throw new Error(`the ready line has listeners with no port for ${name}: ${JSON.stringify(port)}`)
        }
        listeners[name] = { host: LISTENER_HOST, port }
    }
    return listeners
}

/**
 * The `seed` of a ready line or of a reset answer (`"seed": {"day": "YYYY-MM-DD", "startMs": ms, "utcOffsetMinutes":
 * minutes, "env": name, "key": key}`), or `undefined` when it has none. A value of another shape throws: the harness does
 * not guess the day of a seed.
 */
function seedOf(event: object): SeedStart | undefined {
    if (!('seed' in event) || event.seed === undefined) return undefined
    const given = event.seed
    if (
        typeof given !== 'object' ||
        given === null ||
        !('day' in given) ||
        typeof given.day !== 'string' ||
        !/^\d{4}-\d{2}-\d{2}$/.test(given.day) ||
        !('startMs' in given) ||
        typeof given.startMs !== 'number' ||
        !Number.isSafeInteger(given.startMs) ||
        !('utcOffsetMinutes' in given) ||
        typeof given.utcOffsetMinutes !== 'number' ||
        !Number.isInteger(given.utcOffsetMinutes) ||
        Math.abs(given.utcOffsetMinutes) > MAX_UTC_OFFSET_MINUTES ||
        !('env' in given) ||
        typeof given.env !== 'string' ||
        !('key' in given) ||
        typeof given.key !== 'string'
    ) {
        throw new Error(`the seed is not {day, startMs, utcOffsetMinutes, env, key}: ${JSON.stringify(given)}`)
    }
    return { day: given.day, startMs: given.startMs, utcOffsetMinutes: given.utcOffsetMinutes, env: given.env, key: given.key }
}

/** The `setupToken` of a ready line or of a reset answer, or `undefined` when it has none; another value throws. */
function setupTokenOf(event: object): string | undefined {
    if (!('setupToken' in event) || event.setupToken === undefined) return undefined
    if (typeof event.setupToken !== 'string') throw new Error(`the setupToken is not a text: ${JSON.stringify(event.setupToken)}`)
    return event.setupToken
}

/**
 * The header of the control token: `test-server` refuses each `/_test` call that does not send the `controlToken` of its
 * ready line in it (403 `forbidden`).
 */
export const CONTROL_HEADER = 'x-ferrobase-control'

/** The `controlToken` of a ready line, or `undefined` when it has none; another value throws. */
function controlTokenOf(event: object): string | undefined {
    if (!('controlToken' in event) || event.controlToken === undefined) return undefined
    if (typeof event.controlToken !== 'string') throw new Error('the controlToken of the ready line is not a text')
    return event.controlToken
}

/** What `launch` gives once the child printed its ready line. */
interface Launched {
    child: ChildProcess
    url: string
    listeners: Record<string, ListenerAddress>
    seed: SeedStart | undefined
    setupToken: string | undefined
    controlToken: string | undefined
    exited: Promise<Exit>
    stderr: () => string
}

/**
 * The child, once it printed the ready line. A child that exits before it rejects with what it wrote to stderr; a ready
 * line with bad listeners rejects, and the child gets SIGTERM. The child gets the environment of this process, with the
 * variables of `env` over it.
 */
function launch(binary: string, args: string[], env?: Record<string, string>): Promise<Launched> {
    const child = spawn(binary, args, { stdio: ['pipe', 'pipe', 'pipe'], env: env === undefined ? process.env : { ...process.env, ...env } })
    running.add(child)
    const exited = new Promise<Exit>((resolveExit) => {
        child.once('close', (code, signal) => {
            running.delete(child)
            resolveExit({ code, signal })
        })
    })
    // Only the tail: a server with a verbose log must not grow the memory of a long test file.
    let stderr = ''
    child.stderr?.setEncoding('utf8')
    child.stderr?.on('data', (chunk: string) => {
        stderr = (stderr + chunk).slice(-STDERR_TAIL)
    })
    return new Promise((resolveStart, rejectStart) => {
        child.once('error', (error) => rejectStart(new Error(`cannot run ${binary}: ${error.message}`)))
        child.once('close', (code, signal) => {
            rejectStart(new Error(`ferrobase test-server exited before it was ready (code ${code}, signal ${signal}): ${stderr.trim()}`))
        })
        if (child.stdout === null) {
            rejectStart(new Error('the child has no stdout'))
            return
        }
        const lines = createInterface({ input: child.stdout })
        lines.on('line', (line) => {
            let event: unknown
            try {
                event = JSON.parse(line)
            } catch {
                return
            }
            if (!isReady(event)) return
            let listeners: Record<string, ListenerAddress>
            let seed: SeedStart | undefined
            let setupToken: string | undefined
            let controlToken: string | undefined
            try {
                listeners = listenersOf(event)
                seed = seedOf(event)
                setupToken = setupTokenOf(event)
                controlToken = controlTokenOf(event)
            } catch (error) {
                child.kill('SIGTERM')
                rejectStart(error)
                return
            }
            resolveStart({ child, url: event.url, listeners, seed, setupToken, controlToken, exited, stderr: () => stderr })
        })
    })
}

function isUser(answer: unknown): answer is { id: string; token: string } {
    return (
        typeof answer === 'object' &&
        answer !== null &&
        'id' in answer &&
        typeof answer.id === 'string' &&
        'token' in answer &&
        typeof answer.token === 'string'
    )
}

/** `fetch` of a path against the server at `url` with the bearer `token`. */
function bearerFetch(url: string, token: string): SignedIn['fetch'] {
    return (path, init) => {
        const headers = new Headers(init?.headers)
        headers.set('Authorization', `Bearer ${token}`)
        return fetch(new URL(path, url), { ...init, headers })
    }
}

/**
 * `fetch` of `path` against `url` with `X-Forwarded-For: <address>` (and the headers of `init`, then `more`). The server
 * reads the header only from a trusted proxy: with `trustProxy` the loopback address of the test is that proxy. The
 * address goes into a header value, so only an IP address is accepted (no line break, no host name).
 */
async function fetchFrom(url: string, trustProxy: boolean, address: string, path: string, init?: RequestInit, more?: Headers): Promise<Response> {
    if (!trustProxy) throw new Error('fetchFrom needs startServer({ trustProxy: true }): without a trusted proxy the server ignores X-Forwarded-For')
    if (isIP(address) === 0) throw new TypeError(`fetchFrom: the address must be an IPv4 or IPv6 address, not ${JSON.stringify(address)}`)
    const headers = new Headers(init?.headers)
    // `forEach`, not `for … of`: a project that has the DOM lib without `DOM.Iterable` (e2e/stock) type-checks this file too.
    more?.forEach((value, name) => headers.set(name, value))
    headers.set('X-Forwarded-For', address)
    return fetch(new URL(path, url), { ...init, headers })
}

/** The user that a control route `path` answered with, as a `SignedIn` of the server at `url`. */
function signedIn(url: string, path: string, answer: unknown, trustProxy: boolean): SignedIn {
    if (!isUser(answer)) throw new Error(`${path} answered ${JSON.stringify(answer)}`)
    const { id, token } = answer
    return {
        id,
        token,
        fetch: bearerFetch(url, token),
        fetchFrom: (address, path, init) => fetchFrom(url, trustProxy, address, path, init, new Headers({ Authorization: `Bearer ${token}` })),
    }
}

/** `value` when it is a whole number of `least` or more; else an `Error` that names the option `name`. */
function wholeNumber(name: string, value: number, least: number, most: number): string {
    if (!Number.isSafeInteger(value) || value < least || value > most) {
        throw new Error(`startServer: ${name} must be a whole number from ${least} to ${most}, not ${value}`)
    }
    return String(value)
}

/** The largest `--shared-idle-runtimes` of the binary (`MAX_IDLE_RUNTIMES` of `crates/ferrobase/src/server_code_settings.rs`). */
const MAX_IDLE_RUNTIMES = 1024
/** The largest `--after-hook-concurrency` of the binary (`MAX_AFTER_HOOK_CONCURRENCY` of the same file). */
const MAX_AFTER_HOOK_CONCURRENCY = 1_000_000

/** The env of the child for the server-code options of `startServer`. */
function serverCodeEnv(options: { sharedIdleRuntimes?: number; afterHookConcurrency?: number }): Record<string, string> {
    const env: Record<string, string> = {}
    if (options.sharedIdleRuntimes !== undefined) {
        env.FERROBASE_SERVER_CODE_SHARED_IDLE_RUNTIMES = wholeNumber('sharedIdleRuntimes', options.sharedIdleRuntimes, 0, MAX_IDLE_RUNTIMES)
    }
    if (options.afterHookConcurrency !== undefined) {
        env.FERROBASE_SERVER_CODE_AFTER_HOOK_CONCURRENCY = wholeNumber(
            'afterHookConcurrency',
            options.afterHookConcurrency,
            1,
            MAX_AFTER_HOOK_CONCURRENCY
        )
    }
    return env
}

/** The answer of `server.hooks.settled()`: the failed `after` runs and the failed attempts since the start or the last reset. */
export interface HooksSettled {
    afterFailed: number
    afterAttemptsFailed: number
}

/** The counts of an answer of `/_test/settled`; any other answer is an error. */
function hooksSettled(answer: unknown): HooksSettled {
    if (typeof answer === 'object' && answer !== null && 'afterFailed' in answer && 'afterAttemptsFailed' in answer) {
        const { afterFailed, afterAttemptsFailed } = answer
        if (typeof afterFailed === 'number' && typeof afterAttemptsFailed === 'number') return { afterFailed, afterAttemptsFailed }
    }
    throw new Error(`/_test/settled answered ${JSON.stringify(answer)}`)
}

/**
 * The session of `answer` on the server at `url` (`TestServer.adopt`). An answer of another shape throws `TypeError`,
 * which names the field and never the value (the answer holds live tokens).
 */
function adopted(url: string, answer: unknown, trustProxy: boolean): AdoptedSession {
    if (!isSessionAnswer(answer)) {
        throw new TypeError(`adopt: not a session answer: ${sessionAnswerProblem(answer)} is missing or of the wrong type`)
    }
    const token = answer.accessToken
    return {
        id: answer.user.id,
        token,
        answer,
        fetch: bearerFetch(url, token),
        fetchFrom: (address, path, init) => fetchFrom(url, trustProxy, address, path, init, new Headers({ Authorization: `Bearer ${token}` })),
        async refresh() {
            const { refreshToken } = answer
            if (refreshToken === undefined) throw new Error('adopt: a browser answer has no refresh token (the cookie holds it)')
            const response = await fetch(new URL('/api/auth/refresh', url), {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ refreshToken }),
            })
            const text = await response.text()
            if (!response.ok) throw new Error(`/api/auth/refresh answered ${response.status}: ${text}`)
            return adopted(url, JSON.parse(text), trustProxy)
        },
    }
}

/** `fetch` of `path` against the server at `url`; with `origin: true`, with the server's own `Origin`. */
function serverFetch(url: string, path: string, init?: TestFetchInit): Promise<Response> {
    const { origin, ...rest } = init ?? {}
    if (origin !== true) return fetch(new URL(path, url), rest)
    const headers = new Headers(rest.headers)
    headers.set('Origin', new URL(url).origin)
    return fetch(new URL(path, url), { ...rest, headers })
}

/** The server of a control call: its URL and the control token of its ready line. */
interface ControlTarget {
    url: string
    token: string | undefined
}

/** `POST` of a control route: the answer as it came. */
async function post(target: ControlTarget, path: string, body: unknown): Promise<Response> {
    if (target.token === undefined) throw new Error(`${path}: the ready line of the server has no controlToken`)
    // `Content-Type`, `Host` and the control token are what the control routes require (they refuse a form post, a
    // rebound name and a caller that did not read the ready line).
    return fetch(new URL(path, target.url), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Host: new URL(target.url).host, [CONTROL_HEADER]: target.token },
        body: JSON.stringify(body),
    })
}

/** The JSON body of an answer of a control route; an answer that is not 2xx throws with its status and text. */
async function bodyOf(path: string, response: Response): Promise<unknown> {
    const text = await response.text()
    if (!response.ok) throw new Error(`${path} answered ${response.status}: ${text}`)
    return JSON.parse(text)
}

async function control(target: ControlTarget, path: string, body: unknown): Promise<unknown> {
    return bodyOf(path, await post(target, path, body))
}

/** The array `key` of an answer of `path`; another answer throws. */
function listOf(path: string, answer: unknown, key: string): unknown[] {
    if (typeof answer !== 'object' || answer === null || !(key in answer)) throw new Error(`${path} answered ${JSON.stringify(answer)}`)
    const list: unknown = Reflect.get(answer, key)
    if (!Array.isArray(list)) throw new Error(`${path} answered ${JSON.stringify(answer)}`)
    return list
}

function drainedOf(answer: unknown): { now: number; rounds: number } {
    if (
        typeof answer === 'object' &&
        answer !== null &&
        'now' in answer &&
        typeof answer.now === 'number' &&
        'rounds' in answer &&
        typeof answer.rounds === 'number'
    ) {
        return { now: answer.now, rounds: answer.rounds }
    }
    throw new Error(`/_test/jobs-drain answered ${JSON.stringify(answer)}`)
}

function isQueuedJob(value: unknown): value is QueuedJob {
    return (
        typeof value === 'object' &&
        value !== null &&
        'id' in value &&
        typeof value.id === 'string' &&
        'name' in value &&
        typeof value.name === 'string' &&
        'package' in value &&
        typeof value.package === 'string' &&
        'attempt' in value &&
        typeof value.attempt === 'number' &&
        'nextRunAt' in value &&
        typeof value.nextRunAt === 'number' &&
        'key' in value &&
        isTextOrNull(value.key)
    )
}

function queuedOf(answer: unknown): { jobs: QueuedJob[]; more: boolean } {
    const jobs = listOf('/_test/jobs-list', answer, 'jobs')
    const more: unknown = typeof answer === 'object' && answer !== null && 'more' in answer ? answer.more : undefined
    if (!jobs.every(isQueuedJob) || typeof more !== 'boolean') throw new Error(`/_test/jobs-list answered ${JSON.stringify(answer)}`)
    return { jobs, more }
}

/** A text or `null`: the type of a field of a captured mail that the mail may not have. */
function isTextOrNull(value: unknown): value is string | null {
    return value === null || typeof value === 'string'
}

function isMail(value: unknown): value is CapturedMail {
    return (
        typeof value === 'object' &&
        value !== null &&
        'to' in value &&
        typeof value.to === 'string' &&
        'kind' in value &&
        typeof value.kind === 'string' &&
        'subject' in value &&
        typeof value.subject === 'string' &&
        'text' in value &&
        typeof value.text === 'string' &&
        'html' in value &&
        isTextOrNull(value.html) &&
        'link' in value &&
        isTextOrNull(value.link) &&
        'replyTo' in value &&
        isTextOrNull(value.replyTo) &&
        isOptional(value, 'replyToName', isText) &&
        isOptional(value, 'fromName', isText) &&
        isOptional(value, 'recipients', isRecipients) &&
        isOptional(value, 'headers', isHeaders) &&
        isOptional(value, 'attachments', isAttachments)
    )
}

function isText(value: unknown): value is string {
    return typeof value === 'string'
}

/** True when `object` has no `key`, or has it with a value that passes `check`. */
function isOptional(object: object, key: string, check: (value: unknown) => boolean): boolean {
    return !(key in object) || check(Reflect.get(object, key))
}

function isAddress(value: unknown): value is CapturedAddress {
    return typeof value === 'object' && value !== null && 'address' in value && isText(value.address) && isOptional(value, 'name', isText)
}

function isAddresses(value: unknown): value is CapturedAddress[] {
    return Array.isArray(value) && value.every(isAddress)
}

/** `{to, cc?, bcc?}`, each a list of `{address, name?}`. */
function isRecipients(value: unknown): boolean {
    return (
        typeof value === 'object' &&
        value !== null &&
        'to' in value &&
        isAddresses(value.to) &&
        isOptional(value, 'cc', isAddresses) &&
        isOptional(value, 'bcc', isAddresses)
    )
}

function isHeaders(value: unknown): boolean {
    return typeof value === 'object' && value !== null && !Array.isArray(value) && Object.values(value).every(isText)
}

function isAttachment(value: unknown): value is CapturedAttachment {
    return (
        typeof value === 'object' &&
        value !== null &&
        'name' in value &&
        isText(value.name) &&
        'type' in value &&
        isText(value.type) &&
        'bytes' in value &&
        typeof value.bytes === 'number' &&
        'sha256' in value &&
        isText(value.sha256)
    )
}

function isAttachments(value: unknown): boolean {
    return Array.isArray(value) && value.every(isAttachment)
}

function isDroppedMail(value: unknown): value is DroppedMail {
    return (
        typeof value === 'object' &&
        value !== null &&
        'to' in value &&
        isTextOrNull(value.to) &&
        'kind' in value &&
        typeof value.kind === 'string' &&
        'reason' in value &&
        isDropReason(value.reason)
    )
}

/** The answer of `/_test/mail`: both lists, each item checked; another answer throws. */
function mailAnswerOf(answer: unknown): { mails: CapturedMail[]; dropped: DroppedMail[] } {
    const path = '/_test/mail'
    return {
        mails: itemsOf(path, listOf(path, answer, 'mails'), isMail),
        dropped: itemsOf(path, listOf(path, answer, 'dropped'), isDroppedMail),
    }
}

function isPush(value: unknown): value is CapturedPush {
    return (
        typeof value === 'object' &&
        value !== null &&
        'at' in value &&
        typeof value.at === 'number' &&
        'device' in value &&
        typeof value.device === 'string' &&
        'user' in value &&
        typeof value.user === 'string' &&
        'platform' in value &&
        (value.platform === 'ios' || value.platform === 'android') &&
        'environment' in value &&
        (value.environment === 'production' || value.environment === 'sandbox') &&
        'bundle' in value &&
        typeof value.bundle === 'string' &&
        'payload' in value
    )
}

/** Each item of `list` when each one passes `check`; else it throws. */
function itemsOf<T>(path: string, list: unknown[], check: (value: unknown) => value is T): T[] {
    const items: T[] = []
    for (const item of list) {
        if (!check(item)) throw new Error(`${path} answered an item of another shape: ${JSON.stringify(item)}`)
        items.push(item)
    }
    return items
}

function isStoredRecord(value: unknown): value is StoredRecord {
    return typeof value === 'object' && value !== null && 'id' in value && typeof value.id === 'string'
}

/** The `record` of an answer of `/_test/record`; another answer throws. */
function recordOf(answer: unknown): StoredRecord {
    const record = typeof answer === 'object' && answer !== null && 'record' in answer ? answer.record : undefined
    if (!isStoredRecord(record)) throw new Error(`/_test/record answered ${JSON.stringify(answer)}`)
    return record
}

/**
 * Starts `ferrobase test-server` for `app`. The binary is `binary`, else `FERROBASE_BIN`, else `ferrobase` on the PATH. A
 * test gives `binary`, so that it does not change the environment of its own process. `env` is the seed environment
 * (`--env`; left out: the setting `seed.env`, else `test`): an app that a package seeds starts with the seeded rows of that
 * environment. `settings` are settings of the server, each one passed as `--set <key>=<value>` (`mail.*`, `push.*`,
 * `tls.*`, `http.publicUrl` and `listeners.*` are the server's own and are refused). In a link template
 * (`auth.urls.reset`, `verify`, `emailChange`, `invite`, `setup`, `oauthReturn`) a leading `{origin}` is the origin of the
 * server, whose port is not known before the start: `{ 'auth.urls.invite': '{origin}/invite#token={token}' }`. The auth
 * throttles (spec 14.2) are held by default, since one test worker is one client address; `throttles: true` counts them
 * as `serve` does (`--set test.throttles=on`), for the tests of a limit. The schedules of `cron.schedule` run by the
 * time of the server (`cron: 'real'`, the default); with `cron: 'held'` (`--set test.cron=held`) a schedule fires only
 * when `clock.advance` or `jobs.drain` moves the clock to its time, or at `cron.run`. A reset keeps it. `trustProxy` (`--trusted-proxy 127.0.0.1/32`)
 * makes the loopback address a trusted proxy: the server then reads `X-Forwarded-For` of the test's own requests, so
 * that `fetchFrom` can set the client address of a request. A reset keeps it.
 * `sharedIdleRuntimes` and `afterHookConcurrency` go to the child as `FERROBASE_SERVER_CODE_SHARED_IDLE_RUNTIMES` and
 * `FERROBASE_SERVER_CODE_AFTER_HOOK_CONCURRENCY` (test-server reads them as `serve` does; left out: the defaults of
 * `serve`). A `FERROBASE_SERVER_CODE_*` variable of this process also applies to the child, and an option of
 * `startServer` wins over it; a `serverCode.*` key of `settings` wins over both, as `--set` does. `alwaysReuseRuntimes`
 * adds `--always-reuse-runtimes`. A number that is not valid (not whole, or outside the bounds of the binary: 0 to 1024
 * idle runtimes, 1 to 1,000,000 `after` runs) throws before the spawn, with an error that names the option, the bounds
 * and the value.
 */
export async function startServer(options: {
    app: string
    prebuilt?: string
    env?: string
    settings?: Readonly<Record<string, string>>
    throttles?: boolean
    cron?: 'held' | 'real'
    trustProxy?: boolean
    binary?: string
    sharedIdleRuntimes?: number
    afterHookConcurrency?: number
    alwaysReuseRuntimes?: boolean
}): Promise<TestServer> {
    const childEnv = serverCodeEnv(options)
    const binary = options.binary ?? process.env.FERROBASE_BIN ?? 'ferrobase'
    const trustProxy = options.trustProxy === true
    const args = ['test-server', '--app', options.app]
    if (options.prebuilt !== undefined) args.push('--prebuilt', options.prebuilt)
    if (options.env !== undefined) args.push('--env', options.env)
    if (trustProxy) args.push('--trusted-proxy', '127.0.0.1/32')
    if (options.alwaysReuseRuntimes === true) args.push('--always-reuse-runtimes')
    for (const [key, value] of Object.entries(options.settings ?? {})) args.push('--set', `${key}=${value}`)
    if (options.throttles !== undefined) args.push('--set', `test.throttles=${options.throttles ? 'on' : 'off'}`)
    if (options.cron !== undefined) args.push('--set', `test.cron=${options.cron}`)
    const launched = await launch(binary, args, childEnv)
    const { child, url, listeners, exited, stderr } = launched
    // A child that printed its ready line was spawned, so it has a pid.
    const pid = child.pid
    if (pid === undefined) throw new Error('ferrobase test-server has no process id')
    // Each control call sends the control token of the ready line; a reset keeps it.
    const target: ControlTarget = { url, token: launched.controlToken }
    // The seed and the setup token of the current database: a reset replaces them.
    let current: ResetAnswer = { seed: launched.seed, setupToken: launched.setupToken }
    const advanceClock = async (ms: number) => {
        const answer = await control(target, '/_test/clock', { advanceMs: ms })
        if (typeof answer !== 'object' || answer === null || !('now' in answer) || typeof answer.now !== 'number') {
            throw new Error(`/_test/clock answered ${JSON.stringify(answer)}`)
        }
        return answer.now
    }
    return {
        url,
        pid,
        listeners,
        get seed() {
            return current.seed
        },
        get setupToken() {
            return current.setupToken
        },
        async reset(options) {
            const answer = await control(target, '/_test/reset', { throttles: options?.throttles })
            if (typeof answer !== 'object' || answer === null) throw new Error(`/_test/reset answered ${JSON.stringify(answer)}`)
            current = { seed: seedOf(answer), setupToken: setupTokenOf(answer) }
            return current
        },
        fetch: (path, init) => serverFetch(url, path, init),
        adopt: (answer) => adopted(url, answer, trustProxy),
        fetchFrom: (address, path, init) => fetchFrom(url, trustProxy, address, path, init),
        jobs: {
            async idle() {
                await control(target, '/_test/jobs-idle', {})
            },
            drain: async (options) => drainedOf(await control(target, '/_test/jobs-drain', { withinMs: options?.withinMs ?? 0 })),
            list: async () => queuedOf(await control(target, '/_test/jobs-list', {})),
        },
        hooks: {
            async settled() {
                return hooksSettled(await control(target, '/_test/settled', {}))
            },
        },
        cron: {
            async run(packageName, name) {
                await control(target, '/_test/cron-run', { package: packageName, name })
            },
        },
        clock: {
            advance: (ms) => advanceClock(ms),
            now: () => advanceClock(0),
        },
        async signIn(options) {
            return signedIn(url, '/_test/user', await control(target, '/_test/user', { role: options?.role ?? 'member' }), trustProxy)
        },
        async signInAs(email) {
            return signedIn(url, '/_test/session', await control(target, '/_test/session', { email }), trustProxy)
        },
        async session(email, options) {
            const response = await post(target, '/_test/session', { email, cookie: options.cookie })
            const setCookie = response.headers.get('set-cookie')
            const user = signedIn(url, '/_test/session', await bodyOf('/_test/session', response), trustProxy)
            if (setCookie === null) throw new Error('/_test/session answered no Set-Cookie')
            return { ...user, setCookie }
        },
        async sessionClaim(email) {
            const answer = await control(target, '/_test/session', { email, cookie: true, claim: true })
            const user = signedIn(url, '/_test/session', answer, trustProxy)
            const claim = typeof answer === 'object' && answer !== null && 'claim' in answer ? answer.claim : undefined
            if (typeof claim !== 'string') throw new Error('/_test/session answered no claim')
            return { ...user, claim }
        },
        async mail(filter) {
            const answer = await control(target, '/_test/mail', { to: filter?.to, kind: filter?.kind, settle: filter?.settle ?? true })
            return mailAnswerOf(answer).mails
        },
        async droppedMail(filter) {
            const answer = await control(target, '/_test/mail', { to: filter?.to, kind: filter?.kind, settle: filter?.settle ?? true })
            return mailAnswerOf(answer).dropped
        },
        async push() {
            return itemsOf('/_test/push', listOf('/_test/push', await control(target, '/_test/push', {}), 'pushes'), isPush)
        },
        async stats() {
            const answer = await control(target, '/_test/stats', {})
            if (
                typeof answer !== 'object' ||
                answer === null ||
                !('openSockets' in answer) ||
                typeof answer.openSockets !== 'number' ||
                !('droppedMails' in answer) ||
                typeof answer.droppedMails !== 'number'
            ) {
                throw new Error(`/_test/stats answered ${JSON.stringify(answer)}`)
            }
            return { openSockets: answer.openSockets, droppedMails: answer.droppedMails }
        },
        records: {
            async get(collection, id) {
                const response = await post(target, '/_test/record', { op: 'get', collection, id })
                if (response.status === 404) {
                    await response.body?.cancel()
                    return null
                }
                return recordOf(await bodyOf('/_test/record', response))
            },
            async create(collection, data) {
                return recordOf(await control(target, '/_test/record', { op: 'create', collection, data }))
            },
            async update(collection, id, data) {
                return recordOf(await control(target, '/_test/record', { op: 'update', collection, id, data }))
            },
            async delete(collection, id) {
                await control(target, '/_test/record', { op: 'delete', collection, id })
            },
        },
        async stop() {
            child.stdin?.end()
            const { code, signal } = await exited
            if (code !== 0) {
                throw new Error(`ferrobase test-server did not stop in order (code ${code}, signal ${signal}): ${stderr().trim()}`)
            }
        },
    }
}
