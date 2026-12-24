// A test server with auth (plan Task 16): `target/release/ferrobase-test serve`, whose clock `advanceClock` moves, and
// users made with `ferrobase auth create-user` through the control socket of the running server. Each wait is on an
// event (the ready line, the exit of a command), never on a time.

import { type ChildProcess, execFile, spawn } from 'node:child_process'
import { createHmac } from 'node:crypto'
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { feedStdin } from './child-stdin.ts'
import { testId } from './helpers.ts'

const repo = resolve(import.meta.dirname, '../..')
/** The binary of the product: the CLI that makes users and tokens. */
export const BINARY = join(process.env.CARGO_TARGET_DIR ?? join(repo, 'target'), 'release/ferrobase')
/** The binary with the test clock (feature `test-support`). */
export const TEST_BINARY = join(process.env.CARGO_TARGET_DIR ?? join(repo, 'target'), 'release/ferrobase-test')

/** The password of each user that `createUser` makes. */
export const PASSWORD = 'correct horse battery staple 41'

// A test run must not leave a server behind, also when it is killed.
const running = new Set<ChildProcess>()
process.on('exit', () => {
    for (const child of running) {
        child.kill('SIGKILL')
    }
})

function exampleApp(): string {
    const app = process.env.FERROBASE_TEST_APP
    if (!app) {
        throw new Error('FERROBASE_TEST_APP is not set: run the tests with vitest, which runs tests/global-setup.ts')
    }
    return app
}

/** One mail of the capture file `<data>/captured-mail.jsonl` (1c spec section 15.1). */
export interface CapturedMail {
    to: string
    kind: string
    subject: string
    text: string
    link: string | null
}

/** The mails of the capture file `file`, the oldest first; none while the file is missing. */
function capturedMails(file: string): CapturedMail[] {
    if (!existsSync(file)) return []
    return readFileSync(file, 'utf8')
        .split('\n')
        .filter((line) => line !== '')
        .map((line) => JSON.parse(line) as CapturedMail)
}

/**
 * The last mail to `to` (of `kind`, when given) in the capture file of the data directory `data` of the server at
 * `url`, after each mail task that the server started so far has ended (`POST /api/auth/_test/mails-settled`, the
 * test route of `ferrobase-test`). The wait is on that event of the server: an event of the file system can be lost
 * (the wait for one hung on macOS in CI), and a mail that does not come is an error at once.
 */
async function lastMailIn(url: string, data: string, to: string, kind?: string): Promise<CapturedMail> {
    const settled = await fetch(`${url}/api/auth/_test/mails-settled`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: '{}',
    })
    if (!settled.ok) {
        throw new Error(`the mail tasks of the server did not settle: ${settled.status} ${await settled.text()}`)
    }
    const file = join(data, 'captured-mail.jsonl')
    const mail = capturedMails(file)
        .filter((each) => each.to === to && (kind === undefined || each.kind === kind))
        .at(-1)
    if (mail === undefined) {
        throw new Error(`no mail to ${to}${kind === undefined ? '' : ` of the kind ${kind}`} after each mail task of the server ended`)
    }
    return mail
}

/** The answer of a `--json` command of `ferrobase auth`. */
export type CliAnswer = { ok: true; result: Record<string, unknown> } | { ok: false; error: { code: string; message: string } }

export interface AuthServer {
    /** `http://127.0.0.1:<port>`. */
    url: string
    /** `ws://127.0.0.1:<port>/ws`. */
    wsUrl: string
    /** The data directory. */
    data: string
    /** The issuer of the test provider (`http://127.0.0.1:<port>`), or null when the server has none. */
    issuer: string | null
    /** The `oidc` provider row `id` of the test provider (`ferrobase auth provider set`), with the client id `client-<id>`. */
    oidcProvider(id: string): Promise<void>
    /** Makes a user named `name` (id `testId(name)`, email `<name>@example.test`, the password {@link PASSWORD}). */
    createUser(name: string, role?: string): Promise<string>
    /** A new session of the user by `ferrobase auth token --user <id> --json`: its access token. */
    tokenFor(userId: string): Promise<string>
    /**
     * Invites a user named `name` (id `testId(name)`, email `<name>@example.test`) by
     * `ferrobase auth create-user --invite --json`: the id, the invite token and its link (null with no template).
     */
    invite(name: string, role?: string): Promise<{ id: string; token: string; link: string | null }>
    /**
     * The last mail to `to` (of `kind`, when given), from `<data>/captured-mail.jsonl`, after each mail task of the
     * server ended; rejects when there is none then.
     */
    lastMail(to: string, kind?: string): Promise<CapturedMail>
    /** Runs `ferrobase auth <args> --data <dir> --json` and gives its answer. */
    cli(args: readonly string[], stdin?: string): Promise<CliAnswer>
    /** Moves the server's clock by `ms` (`POST /api/auth/_test/clock`) and gives the new time. */
    advanceClock(ms: number): Promise<number>
    /**
     * The TOTP code of the base32 `secret` at the server's time now (RFC 6238: HMAC-SHA-1, 6 digits, a step of 30 s),
     * read with `advanceClock(0)`.
     */
    totpCode(secret: string): Promise<string>
    /** What the server wrote to stderr so far (it also goes to the stderr of the test run). */
    stderr(): string
    /** Resolves when the stderr of the server holds `text`: at once, or when the server writes it. */
    untilStderr(text: string): Promise<void>
    stop(): Promise<void>
}

/** The stderr of a server: kept, passed on to the test run's stderr, and watched for a text. */
interface StderrLog {
    text(): string
    until(text: string): Promise<void>
}

function launch(
    dataDir: string,
    release: boolean,
    set: readonly string[],
    testProvider: boolean,
    app: string
): Promise<{ child: ChildProcess; url: string; issuer: string | null; log: StderrLog }> {
    const settings = set.flatMap((pair) => ['--set', pair])
    const provider = testProvider ? ['--test-provider'] : []
    const args = ['serve', '--app', app, '--data', dataDir, '--port', '0', '--public-url', 'http://localhost', '--aggregate-interval-ms', '0', ...settings, ...provider]
    const child = spawn(release ? BINARY : TEST_BINARY, args, { stdio: ['ignore', 'pipe', 'pipe'] })
    running.add(child)
    child.once('exit', () => running.delete(child))
    let written = ''
    const waiters: { text: string; resolve: () => void }[] = []
    child.stderr?.on('data', (chunk: Buffer) => {
        process.stderr.write(chunk)
        written += chunk.toString('utf8')
        for (const waiter of [...waiters]) {
            if (written.includes(waiter.text)) {
                waiters.splice(waiters.indexOf(waiter), 1)
                waiter.resolve()
            }
        }
    })
    const log: StderrLog = {
        text: () => written,
        until: (text) => (written.includes(text) ? Promise.resolve() : new Promise((resolve) => waiters.push({ text, resolve }))),
    }
    return new Promise((resolveStart, rejectStart) => {
        child.once('exit', (code, signal) => rejectStart(new Error(`ferrobase-test exited before it was ready (code ${code}, signal ${signal})`)))
        const lines = createInterface({ input: child.stdout ?? undefined })
        // The line of the test provider comes before the ready line (`ferrobase-test serve --test-provider`).
        let issuer: string | null = null
        lines.on('line', (line) => {
            const event: unknown = JSON.parse(line)
            if (typeof event !== 'object' || event === null || !('event' in event)) return
            if (event.event === 'test_provider' && 'issuer' in event && typeof event.issuer === 'string') {
                issuer = event.issuer
            }
            if (event.event === 'ready' && 'url' in event && typeof event.url === 'string') {
                lines.close()
                resolveStart({ child, url: event.url, issuer, log })
            }
        })
    })
}

/** Runs `binary` with `args` and `stdin`, and gives its stdout. A failure of the process rejects with its stderr. */
export function run(binary: string, args: readonly string[], stdin?: string): Promise<{ code: number; stdout: string }> {
    return new Promise((resolveRun, rejectRun) => {
        const child = execFile(binary, [...args], (error, stdout, stderr) => {
            const code = error === null ? 0 : typeof error.code === 'number' ? error.code : -1
            if (code < 0) {
                rejectRun(new Error(`${binary} ${args.join(' ')} failed: ${error?.message ?? ''} ${stderr}`))
                return
            }
            resolveRun({ code, stdout })
        })
        feedStdin(child, stdin, rejectRun)
    })
}

/**
 * Starts `ferrobase-test serve`; with `release`, the binary of the product (`ferrobase serve`), which has no test route.
 * `set` gives start-time settings (`KEY=VALUE`, as `--set`). With `testProvider`, the server also starts the test OIDC
 * provider (`--test-provider`; plan Task 35), whose issuer is `issuer`. `app` is the app to serve; left out, the copy of
 * the example app.
 */
export async function startAuthServer(
    options: { release?: boolean; set?: readonly string[]; testProvider?: boolean; app?: string } = {}
): Promise<AuthServer> {
    const data = mkdtempSync(join(tmpdir(), 'ferrobase-auth-test-'))
    const { child, url, issuer, log } = await launch(
        data,
        options.release === true,
        options.set ?? [],
        options.testProvider === true,
        options.app ?? exampleApp()
    )
    const port = new URL(url).port
    const advanceClock = async (ms: number): Promise<number> => {
        const response = await fetch(`http://127.0.0.1:${port}/api/auth/_test/clock`, {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ advanceMs: ms }),
        })
        const body = (await response.json()) as { now?: unknown }
        if (response.status !== 200 || typeof body.now !== 'number') throw new Error(`the clock route answered ${response.status}`)
        return body.now
    }
    const cli = async (args: readonly string[], stdin?: string): Promise<CliAnswer> => {
        const { stdout } = await run(BINARY, ['auth', ...args, '--data', data, '--json'], stdin)
        return JSON.parse(stdout) as CliAnswer
    }
    const ok = async (args: readonly string[], stdin?: string): Promise<Record<string, unknown>> => {
        const answer = await cli(args, stdin)
        if (!answer.ok) throw new Error(`ferrobase auth ${args[0]}: ${answer.error.code}: ${answer.error.message}`)
        return answer.result
    }
    return {
        url: `http://127.0.0.1:${port}`,
        wsUrl: `ws://127.0.0.1:${port}/ws`,
        data,
        issuer,
        async oidcProvider(id) {
            if (issuer === null) throw new Error('the server has no test provider: start it with testProvider')
            const args = ['provider', 'set', id, '--kind', 'oidc', '--issuer', issuer, '--client-id', `client-${id}`, '--name', id, '--enabled', '--client-secret-stdin']
            await ok(args, 'a test client secret\n')
        },
        async createUser(name, role = 'member') {
            const id = testId(name)
            await ok(['create-user', '--email', `${name}@example.test`, '--role', role, '--id', id, '--name', name, '--password-stdin'], `${PASSWORD}\n`)
            return id
        },
        async tokenFor(userId) {
            const result = await ok(['token', '--user', userId])
            if (typeof result.accessToken !== 'string') throw new Error('ferrobase auth token gave no access token')
            return result.accessToken
        },
        async invite(name, role = 'member') {
            const id = testId(name)
            const result = await ok(['create-user', '--email', `${name}@example.test`, '--role', role, '--id', id, '--name', name, '--invite'])
            const invite = result.invite
            if (typeof invite !== 'object' || invite === null || !('token' in invite) || typeof invite.token !== 'string') {
                throw new Error('ferrobase auth create-user --invite gave no invite token')
            }
            const link = 'link' in invite && typeof invite.link === 'string' ? invite.link : null
            return { id, token: invite.token, link }
        },
        lastMail: (to, kind) => lastMailIn(`http://127.0.0.1:${port}`, data, to, kind),
        cli,
        stderr: () => log.text(),
        untilStderr: (text) => log.until(text),
        advanceClock,
        async totpCode(secret) {
            return totpAt(secret, await advanceClock(0))
        },
        async stop() {
            if (child.exitCode === null && child.signalCode === null) {
                await new Promise<void>((resolveStop) => {
                    child.once('exit', () => resolveStop())
                    child.kill('SIGTERM')
                })
            }
            rmSync(data, { recursive: true, force: true })
        },
    }
}

/** The bytes of the base32 text `text` (RFC 4648, no padding; case and `=` are ignored). */
function base32Bytes(text: string): Buffer {
    const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
    let bits = 0
    let value = 0
    const bytes: number[] = []
    for (const char of text.toUpperCase().replace(/=+$/, '')) {
        const index = alphabet.indexOf(char)
        if (index < 0) throw new Error(`${char} is not a base32 character`)
        value = (value << 5) | index
        bits += 5
        if (bits >= 8) {
            bits -= 8
            bytes.push((value >>> bits) & 0xff)
        }
    }
    return Buffer.from(bytes)
}

/** The TOTP code of the base32 `secret` at `nowMs` (RFC 6238 with HMAC-SHA-1, 6 digits and a step of 30 s). */
export function totpAt(secret: string, nowMs: number): string {
    const counter = Buffer.alloc(8)
    counter.writeBigUInt64BE(BigInt(Math.floor(nowMs / 30_000)))
    const mac = createHmac('sha1', base32Bytes(secret)).update(counter).digest()
    const offset = (mac.at(-1) ?? 0) & 0x0f
    const number = mac.readUInt32BE(offset) & 0x7fffffff
    return String(number % 1_000_000).padStart(6, '0')
}

/** A socket factory for `connect({ webSocketFactory })` that counts the sockets it opens and keeps each close code. */
export function countingSockets(): { opens: () => number; closes: number[]; factory: (url: string) => WebSocket; untilClose(code: number): Promise<void> } {
    let opened = 0
    const closes: number[] = []
    const waiters: { code: number; resolve: () => void }[] = []
    return {
        opens: () => opened,
        closes,
        factory(url) {
            opened += 1
            const socket = new WebSocket(url)
            socket.addEventListener('close', (event) => {
                closes.push(event.code)
                for (const waiter of [...waiters]) {
                    if (waiter.code === event.code) {
                        waiters.splice(waiters.indexOf(waiter), 1)
                        // After the connection's own listener of this event.
                        queueMicrotask(waiter.resolve)
                    }
                }
            })
            return socket
        },
        untilClose(code) {
            if (closes.includes(code)) return Promise.resolve()
            return new Promise((resolveClose) => waiters.push({ code, resolve: resolveClose }))
        },
    }
}

/** One request through {@link recordingFetch}: the method, the path and the status of the answer. */
export interface Recorded {
    method: string
    path: string
    status: number
    /** The `credentials` of the request (`include` sends the refresh cookie in a browser). */
    credentials: RequestCredentials | undefined
}

/**
 * A `fetch` for `createAuth({ fetch })` that records each request. `hold(path)` keeps the next request of that path
 * until the test calls the release function that it gives.
 */
export function recordingFetch(): { fetch: typeof fetch; requests: Recorded[]; count(path: string): number; hold(path: string): () => void } {
    const requests: Recorded[] = []
    const holds = new Map<string, Promise<void>>()
    const recording = async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
        const url = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url)
        const held = holds.get(url.pathname)
        if (held !== undefined) {
            holds.delete(url.pathname)
            await held
        }
        const response = await fetch(input, init)
        requests.push({ method: init?.method ?? 'GET', path: url.pathname, status: response.status, credentials: init?.credentials })
        return response
    }
    return {
        fetch: recording as typeof fetch,
        requests,
        count: (path) => requests.filter((request) => request.path === path).length,
        hold(path) {
            let release = () => {}
            holds.set(
                path,
                new Promise<void>((resolveHold) => {
                    release = resolveHold
                })
            )
            return () => release()
        },
    }
}

/** A {@link TokenStorage} in memory, that also counts its writes. */
export function memoryStorage(): { get(key: string): Promise<string | null>; set(key: string, value: string | null): Promise<void>; values: Map<string, string>; sets: (string | null)[] } {
    const values = new Map<string, string>()
    const sets: (string | null)[] = []
    return {
        values,
        sets,
        get: async (key) => values.get(key) ?? null,
        async set(key, value) {
            sets.push(value)
            if (value === null) values.delete(key)
            else values.set(key, value)
        },
    }
}
