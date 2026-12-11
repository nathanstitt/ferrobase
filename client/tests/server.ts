import { type ChildProcess, execFile, spawn } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { testId } from './helpers.ts'

const repo = resolve(import.meta.dirname, '../..')
const binary = join(repo, 'target/release/ferrobase')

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
// `testId(name)`. tests/rules.test.ts acts as dave (an admin), erin and frank.
const DEV_USERS = ['alice', 'bob', 'dave', 'erin', 'frank']
const DEV_ROLES: Readonly<Record<string, string>> = { dave: 'admin' }

/** What a test can change in the server that it starts. */
export interface ServerOptions {
    /**
     * The least time between two runs of a dirty aggregate, in ms (the hidden flag `--aggregate-interval-ms`). Left out: the
     * server's own 250 ms. A test that waits for a live aggregate sets 0, so that it waits for a frame and not for a time.
     */
    aggregateIntervalMs?: number
    /**
     * Roles to set, by user name, in addition to dave's `admin` (`--dev-user <id>:<role>`). A user that is not named keeps
     * the role that it has. The role is part of the session fingerprint, so a restart that changes the role of a user
     * gives that user's next `ready` as not resumed.
     */
    roles?: Readonly<Record<string, string>>
}

function launch(dataDir: string, port: number, options: ServerOptions): Promise<Started> {
    const roles: Record<string, string | undefined> = { ...DEV_ROLES, ...options.roles }
    const devUsers = DEV_USERS.flatMap((name) => {
        const role = roles[name]
        return ['--dev-user', role === undefined ? testId(name) : `${testId(name)}:${role}`]
    })
    const interval = options.aggregateIntervalMs === undefined ? [] : ['--aggregate-interval-ms', String(options.aggregateIntervalMs)]
    // `--prebuilt`: the web build of the run, made once by tests/global-setup.ts. A server that built the web app at each
    // start and restart (hundreds in a run, each with a thread for every core) took the CPU from the test files that
    // run at the same time, and their tests ran past the time-out.
    const web = ['--prebuilt', fromSetup('FERROBASE_TEST_WEB')]
    const app = fromSetup('FERROBASE_TEST_APP')
    const child = spawn(binary, ['serve', '--app', app, '--data', dataDir, '--port', String(port), '--insecure-dev-auth', ...web, ...interval, ...devUsers], {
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
    let current = await launch(dataDir, 0, options)
    let currentOptions = options
    // The same port is needed after a restart, so that the client reconnects to the same url.
    const port = current.port
    return {
        url: `http://127.0.0.1:${port}`,
        wsUrl: `ws://127.0.0.1:${port}/ws`,
        async stop() {
            await terminate(current.child)
            rmSync(dataDir, { recursive: true, force: true })
        },
        async restart(options) {
            currentOptions = options ?? currentOptions
            await terminate(current.child)
            current = await launch(dataDir, port, currentOptions)
        },
        async restartWithNewId() {
            await terminate(current.child)
            await new Promise<void>((resolveRun, rejectRun) => {
                execFile(binary, ['data', 'new-id', '--data', dataDir], (error) => (error === null ? resolveRun() : rejectRun(error)))
            })
            current = await launch(dataDir, port, currentOptions)
        },
    }
}
