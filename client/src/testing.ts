// `@ferrobase/client/testing`: the harness of the tests of an app. `startServer` runs `ferrobase test-server`, a child
// process of the test (the server is a Rust binary: no Node add-on is allowed), with a temporary data directory of its
// own, a clock that the test moves and the control routes below `/_test/`.
import { type ChildProcess, spawn } from 'node:child_process'
import { isIP } from 'node:net'
import { createInterface } from 'node:readline'
import { isSessionAnswer, type SessionAnswer, sessionAnswerProblem } from './auth/http.ts'

/** A running `ferrobase test-server`. */
export interface TestServer {
    /** The base URL of the server, `http://127.0.0.1:<port>`. */
    readonly url: string
    /**
     * The JS listeners of the app, by full name (`notes.hello`): `test-server` binds each one on `127.0.0.1` with a free
     * port, plain (no TLS). A test connects with `node:net`: `net.connect(server.listeners['notes.hello'])`.
     */
    readonly listeners: Readonly<Record<string, ListenerAddress>>
    /**
     * The start of the seed clock, when the app has a seed (else `undefined`): `day` is its UTC day `YYYY-MM-DD` and
     * `startMs` the time where `Date` of the seed starts (UTC noon of the day for `seed.clock` `today` or a day; midnight of
     * `2026-01-01` for `fixed`); `utcOffsetMinutes` is `seed.utcOffsetMinutes` (0 by default). A test anchors its expected
     * dates on it.
     */
    readonly seed?: SeedStart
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
        /** Resolves when no schedule is due, no job runs and no job is due at the time of the server's clock. */
        idle(): Promise<void>
    }
    readonly hooks: {
        /** Resolves when no `after` hook is queued or running. */
        settled(): Promise<void>
    }
    readonly clock: {
        /** Moves the clock of the server forward by `ms` (0 or more); the result is the time of the server now, in ms since the Unix epoch. */
        advance(ms: number): Promise<number>
    }
    readonly mail: {
        /**
         * The last 100 mails that the server captured (auth mail and `mail.send` of server code), the oldest first. A bcc
         * recipient is only in `recipients.bcc`: the server never writes it in a header. Empty when the server sends by SMTP.
         */
        captured(): Promise<CapturedMail[]>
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
    /** Closes the stdin of the server and waits for its exit. The server removes its data directory at its end. */
    stop(): Promise<void>
}

/** A mail of `TestServer.mail.captured()`. The fields after `link` are those of a mail of server code. */
export interface CapturedMail {
    /** The first `to` address. */
    to: string
    /** What the mail is for (`reset`, `verify`, … for auth mail). */
    kind: string
    subject: string
    text: string
    html?: string
    link: string | null
    replyTo?: string
    replyToName?: string
    /** The name that replaces the name of `mail.from`. */
    fromName?: string
    recipients?: { to: CapturedAddress[]; cc?: CapturedAddress[]; bcc?: CapturedAddress[] }
    /** The headers of a mail of server code (`Auto-Submitted`, `X-Ferrobase-Origin` and the one app header, if any). */
    headers?: Record<string, string>
    /** What each attachment is: its filename, its type, its size in bytes and the lower-hex SHA-256 of its content, never the content. */
    attachments?: { name: string; type: string; bytes: number; sha256: string }[]
}

/** A recipient of a `CapturedMail`. */
export interface CapturedAddress {
    address: string
    name?: string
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
    return typeof event === 'object' && event !== null && 'event' in event && event.event === 'ready' && 'url' in event && typeof event.url === 'string'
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
 * The `seed` of a ready line (`"seed": {"day": "YYYY-MM-DD", "startMs": ms, "utcOffsetMinutes": minutes}`), or
 * `undefined` when the line has none. A value of another shape throws: the harness does not guess the day of a seed.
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
        Math.abs(given.utcOffsetMinutes) > MAX_UTC_OFFSET_MINUTES
    ) {
        throw new Error(`the ready line has a seed that is not {day, startMs, utcOffsetMinutes}: ${JSON.stringify(given)}`)
    }
    return { day: given.day, startMs: given.startMs, utcOffsetMinutes: given.utcOffsetMinutes }
}

/** What `launch` gives once the child printed its ready line. */
interface Launched {
    child: ChildProcess
    url: string
    listeners: Record<string, ListenerAddress>
    seed: SeedStart | undefined
    exited: Promise<Exit>
    stderr: () => string
}

/**
 * The child, once it printed the ready line. A child that exits before it rejects with what it wrote to stderr; a ready
 * line with bad listeners rejects, and the child gets SIGTERM.
 */
function launch(binary: string, args: string[]): Promise<Launched> {
    const child = spawn(binary, args, { stdio: ['pipe', 'pipe', 'pipe'] })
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
            try {
                listeners = listenersOf(event)
                seed = seedOf(event)
            } catch (error) {
                child.kill('SIGTERM')
                rejectStart(error)
                return
            }
            resolveStart({ child, url: event.url, listeners, seed, exited, stderr: () => stderr })
        })
    })
}

function isUser(answer: unknown): answer is { id: string; token: string } {
    return (
        typeof answer === 'object' && answer !== null && 'id' in answer && typeof answer.id === 'string' && 'token' in answer && typeof answer.token === 'string'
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

// The capture file and `/_test/mail` use snake_case keys; `CapturedMail` uses camelCase. A key that is not in a map is dropped.
const MAIL_KEYS = new Map<string, keyof CapturedMail>([
    ['to', 'to'],
    ['kind', 'kind'],
    ['subject', 'subject'],
    ['text', 'text'],
    ['html', 'html'],
    ['link', 'link'],
    ['reply_to', 'replyTo'],
    ['reply_to_name', 'replyToName'],
    ['from_name', 'fromName'],
    ['recipients', 'recipients'],
    ['headers', 'headers'],
    ['attachments', 'attachments'],
])
const ATTACHMENT_KEYS = new Map<string, string>([
    ['name', 'name'],
    ['type', 'type'],
    ['bytes', 'bytes'],
    ['sha256', 'sha256'],
])
const ADDRESS_KEYS = new Map<string, string>([
    ['address', 'address'],
    ['name', 'name'],
])
const RECIPIENT_KEYS = new Map<string, string>([
    ['to', 'to'],
    ['cc', 'cc'],
    ['bcc', 'bcc'],
])

function malformed(what: string, value: unknown): Error {
    return new Error(`/_test/mail answered ${what}: ${JSON.stringify(value)}`)
}

/** `value` with each key renamed by `keys`; a key that `keys` does not have is dropped. */
function renamed(value: unknown, keys: ReadonlyMap<string, string>, what: string): Record<string, unknown> {
    if (typeof value !== 'object' || value === null || Array.isArray(value)) throw malformed(`${what} that is no object`, value)
    const out: Record<string, unknown> = {}
    for (const [key, field] of Object.entries(value)) {
        const name = keys.get(key)
        if (name !== undefined) out[name] = field
    }
    return out
}

/** Throws unless each of `required` is a text in `record` and each of `optional` is a text or absent. */
function checkTexts(record: Record<string, unknown>, required: readonly string[], optional: readonly string[], what: string, line: unknown): void {
    for (const key of required) if (typeof record[key] !== 'string') throw malformed(`${what} whose ${key} is no text`, line)
    for (const key of optional) if (record[key] !== undefined && typeof record[key] !== 'string') throw malformed(`${what} whose ${key} is no text`, line)
}

/** A list of `{address, name?}`; `undefined` stays `undefined` unless `required`. */
function capturedAddresses(value: unknown, required: boolean, line: unknown): Record<string, unknown>[] | undefined {
    if (value === undefined && !required) return undefined
    if (!Array.isArray(value)) throw malformed('a mail whose recipient list is no array', line)
    return value.map((entry) => {
        const address = renamed(entry, ADDRESS_KEYS, 'a recipient')
        checkTexts(address, ['address'], ['name'], 'a recipient', line)
        return address
    })
}

/** A line of the capture file as a `CapturedMail`; a field of a wrong type throws. */
function capturedMail(line: unknown): CapturedMail {
    const mail = renamed(line, MAIL_KEYS, 'a mail')
    checkTexts(mail, ['to', 'kind', 'subject', 'text'], ['html', 'replyTo', 'replyToName', 'fromName'], 'a mail', line)
    if (mail.link !== null && typeof mail.link !== 'string') throw malformed('a mail whose link is no text or null', line)
    if (mail.recipients !== undefined) {
        const recipients = renamed(mail.recipients, RECIPIENT_KEYS, 'a recipient set')
        const to = capturedAddresses(recipients.to, true, line)
        const cc = capturedAddresses(recipients.cc, false, line)
        const bcc = capturedAddresses(recipients.bcc, false, line)
        mail.recipients = { to, ...(cc === undefined ? {} : { cc }), ...(bcc === undefined ? {} : { bcc }) }
    }
    const { headers } = mail
    if (headers !== undefined) {
        if (typeof headers !== 'object' || headers === null || Array.isArray(headers)) throw malformed('a header set that is no object', line)
        if (!Object.values(headers).every((value) => typeof value === 'string')) throw malformed('a header whose value is no text', line)
    }
    if (mail.attachments !== undefined) {
        if (!Array.isArray(mail.attachments)) throw malformed('a mail whose attachments are no array', line)
        mail.attachments = mail.attachments.map((entry) => {
            const attachment = renamed(entry, ATTACHMENT_KEYS, 'an attachment')
            checkTexts(attachment, ['name', 'type', 'sha256'], [], 'an attachment', line)
            if (typeof attachment.bytes !== 'number') throw malformed('an attachment whose bytes is no number', line)
            return attachment
        })
    }
    return mail as unknown as CapturedMail
}

async function control(url: string, path: string, body: unknown): Promise<unknown> {
    // `Content-Type` and `Host` are what the control routes require (they refuse a form post and a rebound name).
    const response = await fetch(new URL(path, url), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Host: new URL(url).host },
        body: JSON.stringify(body),
    })
    const text = await response.text()
    if (!response.ok) throw new Error(`${path} answered ${response.status}: ${text}`)
    return JSON.parse(text)
}

/**
 * Starts `ferrobase test-server` for `app`. The binary is `binary`, else `FERROBASE_BIN`, else `ferrobase` on the PATH. A
 * test gives `binary`, so that it does not change the environment of its own process. `env` is the seed environment
 * (`--env`; left out: the setting `seed.env`, else `test`): an app that a package seeds starts with the seeded rows of that
 * environment. `trustProxy` (`--trusted-proxy 127.0.0.1/32`) makes the loopback address a trusted proxy: the server then
 * reads `X-Forwarded-For` of the test's own requests, so that `fetchFrom` can set the client address of a request.
 */
export async function startServer(options: { app: string; prebuilt?: string; env?: string; binary?: string; trustProxy?: boolean }): Promise<TestServer> {
    const binary = options.binary ?? process.env.FERROBASE_BIN ?? 'ferrobase'
    const trustProxy = options.trustProxy === true
    const args = ['test-server', '--app', options.app]
    if (options.prebuilt !== undefined) args.push('--prebuilt', options.prebuilt)
    if (options.env !== undefined) args.push('--env', options.env)
    if (trustProxy) args.push('--trusted-proxy', '127.0.0.1/32')
    const { child, url, listeners, seed, exited, stderr } = await launch(binary, args)
    return {
        url,
        listeners,
        seed,
        fetch: (path, init) => serverFetch(url, path, init),
        adopt: (answer) => adopted(url, answer, trustProxy),
        fetchFrom: (address, path, init) => fetchFrom(url, trustProxy, address, path, init),
        jobs: {
            async idle() {
                await control(url, '/_test/jobs-idle', {})
            },
        },
        hooks: {
            async settled() {
                await control(url, '/_test/settled', {})
            },
        },
        clock: {
            async advance(ms) {
                const answer = await control(url, '/_test/clock', { advanceMs: ms })
                if (typeof answer !== 'object' || answer === null || !('now' in answer) || typeof answer.now !== 'number') {
                    throw new Error(`/_test/clock answered ${JSON.stringify(answer)}`)
                }
                return answer.now
            },
        },
        mail: {
            async captured() {
                const answer = await control(url, '/_test/mail', {})
                if (typeof answer !== 'object' || answer === null || !('mails' in answer) || !Array.isArray(answer.mails)) {
                    throw new Error(`/_test/mail answered ${JSON.stringify(answer)}`)
                }
                return answer.mails.map(capturedMail)
            },
        },
        async signIn(options) {
            return signedIn(url, '/_test/user', await control(url, '/_test/user', { role: options?.role ?? 'member' }), trustProxy)
        },
        async signInAs(email) {
            return signedIn(url, '/_test/session', await control(url, '/_test/session', { email }), trustProxy)
        },
        async stop() {
            child.stdin?.end()
            const { code, signal } = await exited
            if (code !== 0) throw new Error(`ferrobase test-server did not stop in order (code ${code}, signal ${signal}): ${stderr().trim()}`)
        },
    }
}
