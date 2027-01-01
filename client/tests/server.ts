import { type ChildProcess, execFile, spawn } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { feedStdin } from './child-stdin.ts'
import { testId } from './helpers.ts'

const repo = resolve(import.meta.dirname, '../..')
const binary = join(process.env.CARGO_TARGET_DIR ?? join(repo, 'target'), 'release/ferrobase')

// The copy of the example app that tests/global-setup.ts makes for the run, and its web build.
function fromSetup(name: 'FERROBASE_TEST_APP' | 'FERROBASE_TEST_WEB'): string {
    const value = process.env[name]
    if (!value) {
        throw new Error(`${name} is not set: run the tests with vitest, which runs tests/global-setup.ts`)
    }
    return value
}

// A test run must not leave a server behind, also when it is killed.
const running = new Set<ChildProcess>()
process.on('exit', () => {
    for (const child of running) {
        child.kill('SIGKILL')
    }
})

export interface TestServer {
    url: string
    wsUrl: string
    /**
     * An access token of `userId` (`ferrobase auth token --user <id> --json`). The same token comes again for the same
     * user until `fresh` asks for a new session (a connection whose `hello` the server refused).
     */
    tokenFor(userId: string, fresh?: boolean): Promise<string>
    stop(): Promise<void>
    /**
     * Stops the server and starts it again on the same port and data directory. `options` replaces those of the start
     * for this and each later restart.
     */
    restart(options?: ServerOptions): Promise<void>
    /** Stops the server, gives its data directory a new database id (`ferrobase data new-id --data <dir>`), and starts it again on the same port. */
    restartWithNewId(): Promise<void>
}

interface Started {
    child: ChildProcess
    port: number
}

const START_DEADLINE_MS = 60_000

// The users that the client tests act as: `owner` is a relation to `users`, so each must exist. A user id is
// `testId(name)`. tests/rules.test.ts acts as dave (an admin), erin and frank. The server makes no user: each is made
// with `ferrobase auth create-user` before the first start (plan Task 17).
const USERS = ['alice', 'bob', 'dave', 'erin', 'frank']
const ROLES: Readonly<Record<string, string>> = { dave: 'admin' }

/** The password of each user of the test server. */
export const TEST_PASSWORD = 'correct horse battery staple 41'

/** What a test can change in the server that it starts. */
export interface ServerOptions {
    /**
     * The least time between two runs of a dirty aggregate, in ms (the hidden flag `--aggregate-interval-ms`). Left out: the
     * server's own 250 ms. A test that waits for a live aggregate sets 0, so that it waits for a frame and not for a time.
     */
    aggregateIntervalMs?: number
    /**
     * The most rows of a snapshot and the most entries of a delta (the hidden flag `--row-limit`; `ready` tells it as
     * `maxSnapshotRows`). Left out: the server's own 10 000. A test that passes a limit sets a small one, so that it writes
     * a few rows and not thousands.
     */
    rowLimit?: number
    /**
     * The most rows of one step of a delete that drains (`--writes-drain-chunk-rows`). Left out: the server's own 1000.
     * A test of a drain sets a small one, so that it writes a few rows and not thousands.
     */
    drainChunkRows?: number
    /**
     * Roles to set, by user name, in addition to dave's `admin` (`ferrobase auth set-role` while the server is stopped).
     * A user that is not named keeps the role that it has. The role is part of the session fingerprint, so a restart
     * that changes the role of a user gives that user's next `ready` as not resumed.
     */
    roles?: Readonly<Record<string, string>>
}

/** Runs `ferrobase <args>` with `stdin`, and gives its stdout. A failure rejects with its stderr. */
function run(args: readonly string[], stdin?: string): Promise<string> {
    return new Promise((resolveRun, rejectRun) => {
        const child = execFile(binary, [...args], (error, stdout, stderr) => {
            if (error !== null) {
                rejectRun(new Error(`ferrobase ${args.slice(0, 2).join(' ')} failed: ${error.message} ${stdout} ${stderr}`))
                return
            }
            resolveRun(stdout)
        })
        feedStdin(child, stdin, rejectRun)
    })
}

/** Runs `ferrobase auth <args> --data <dir> --json` with no server (the direct path) and gives its `result`. */
async function auth(dataDir: string, args: readonly string[], stdin?: string): Promise<Record<string, unknown>> {
    const direct = ['--app', fromSetup('FERROBASE_TEST_APP'), '--public-url', 'http://localhost']
    const answer = JSON.parse(await run(['auth', ...args, '--data', dataDir, '--json', ...direct], stdin)) as
        | { ok: true; result: Record<string, unknown> }
        | { ok: false; error: { code: string; message: string } }
    if (!answer.ok) {
        throw new Error(`ferrobase auth ${args[0]}: ${answer.error.code}: ${answer.error.message}`)
    }
    return answer.result
}

// The users, made one at a time: each command takes the lock of the data directory.
async function makeUsers(dataDir: string): Promise<void> {
    for (const name of USERS) {
        const role = ROLES[name] ?? 'member'
        await auth(dataDir, ['create-user', '--email', `${name}@example.test`, '--role', role, '--id', testId(name), '--name', name, '--password-stdin'], `${TEST_PASSWORD}\n`)
    }
}

// The roles of `options`, set while the server is stopped.
async function setRoles(dataDir: string, options: ServerOptions): Promise<void> {
    for (const [name, role] of Object.entries(options.roles ?? {})) {
        await auth(dataDir, ['set-role', '--user', testId(name), '--role', role])
    }
}

function launch(dataDir: string, port: number, options: ServerOptions): Promise<Started> {
    const interval = options.aggregateIntervalMs === undefined ? [] : ['--aggregate-interval-ms', String(options.aggregateIntervalMs)]
    const rowLimit = options.rowLimit === undefined ? [] : ['--row-limit', String(options.rowLimit)]
    const drainChunk = options.drainChunkRows === undefined ? [] : ['--writes-drain-chunk-rows', String(options.drainChunkRows)]
    // The first start is on port 0, so the URL has no port. The origin is local, which the sync server lets in anyway.
    const publicUrl = ['--public-url', 'http://localhost']
    // `--prebuilt`: the web build of the run, made once by tests/global-setup.ts. A server that built the web app at each
    // start and restart (hundreds in a run, each with a thread for every core) took the CPU from the test files that
    // run at the same time, and their tests ran past the time-out.
    const web = ['--prebuilt', fromSetup('FERROBASE_TEST_WEB')]
    const app = fromSetup('FERROBASE_TEST_APP')
    const child = spawn(binary, ['serve', '--app', app, '--data', dataDir, '--port', String(port), ...publicUrl, ...web, ...interval, ...rowLimit, ...drainChunk], {
        stdio: ['ignore', 'pipe', 'inherit'],
    })
    running.add(child)
    child.once('exit', () => running.delete(child))
    return new Promise<Started>((resolveStart, rejectStart) => {
        const deadline = setTimeout(() => {
            child.kill('SIGKILL')
            rejectStart(new Error(`ferrobase did not print a ready line within ${START_DEADLINE_MS} ms`))
        }, START_DEADLINE_MS)
        child.once('exit', (code, signal) => {
            clearTimeout(deadline)
            rejectStart(new Error(`ferrobase exited before it was ready (code ${code}, signal ${signal})`))
        })
        const lines = createInterface({ input: child.stdout ?? undefined })
        lines.on('line', (line) => {
            const event: unknown = JSON.parse(line)
            if (typeof event === 'object' && event !== null && 'event' in event && event.event === 'ready' && 'url' in event && typeof event.url === 'string') {
                clearTimeout(deadline)
                lines.close()
                resolveStart({ child, port: Number(new URL(event.url).port) })
            }
        })
    })
}

function terminate(child: ChildProcess): Promise<void> {
    if (child.exitCode !== null || child.signalCode !== null) {
        return Promise.resolve()
    }
    return new Promise((resolveStop) => {
        child.once('exit', () => resolveStop())
        child.kill('SIGTERM')
    })
}

export async function startServer(options: ServerOptions = {}): Promise<TestServer> {
    const dataDir = mkdtempSync(join(tmpdir(), 'ferrobase-test-'))
    await makeUsers(dataDir)
    await setRoles(dataDir, options)
    let current = await launch(dataDir, 0, options)
    let currentOptions = options
    // The same port is needed after a restart, so that the client reconnects to the same url.
    const port = current.port
    // The token of each user, made at its first use. A token holds no role (the server reads it at each `hello`), so a
    // change of role keeps it.
    const tokens = new Map<string, Promise<string>>()
    // The `auth token` commands that run: a stop waits for them, so that none takes the direct path into a data
    // directory that the stop removes.
    const commands = new Set<Promise<unknown>>()
    // While a restart or a stop runs, a new `auth token` command waits for its end: between the stop of the old server
    // and the start of the new one, a command finds no socket, takes the direct path and holds the lock of the data
    // directory, and the new server then cannot start ("in use by another ferrobase server").
    let pause: Promise<void> = Promise.resolve()
    const paused = async (work: () => Promise<void>): Promise<void> => {
        let resume: () => void = () => undefined
        // The commands that started before this pause; a later one waits for its end, so it is not waited for here.
        const started = [...commands]
        const before = pause
        pause = new Promise((resolve) => {
            resume = resolve
        })
        try {
            await before
            await Promise.allSettled(started)
            await work()
        } finally {
            resume()
        }
    }
    return {
        url: `http://127.0.0.1:${port}`,
        wsUrl: `ws://127.0.0.1:${port}/ws`,
        tokenFor(userId, fresh = false) {
            const known = tokens.get(userId)
            if (known !== undefined && !fresh) {
                return known
            }
            // Through the control socket of the running server.
            const command = pause.then(() => run(['auth', 'token', '--user', userId, '--data', dataDir, '--json']))
            commands.add(command)
            command.then(
                () => commands.delete(command),
                () => commands.delete(command)
            )
            const made = command.then((stdout) => {
                const answer = JSON.parse(stdout) as { ok: boolean; result?: { accessToken?: unknown } }
                if (!answer.ok || typeof answer.result?.accessToken !== 'string') {
                    throw new Error(`ferrobase auth token gave no access token for ${userId}`)
                }
                return answer.result.accessToken
            })
            // A failed command is not kept: the next call tries again.
            made.catch(() => {
                if (tokens.get(userId) === made) tokens.delete(userId)
            })
            tokens.set(userId, made)
            return made
        },
        async stop() {
            await paused(async () => {
                await terminate(current.child)
                rmSync(dataDir, { recursive: true, force: true })
            })
        },
        async restart(options) {
            currentOptions = options ?? currentOptions
            await paused(async () => {
                await terminate(current.child)
                await setRoles(dataDir, currentOptions)
                current = await launch(dataDir, port, currentOptions)
            })
        },
        async restartWithNewId() {
            await paused(async () => {
                await terminate(current.child)
                await run(['data', 'new-id', '--data', dataDir])
                current = await launch(dataDir, port, currentOptions)
            })
        },
    }
}
