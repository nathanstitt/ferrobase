import { type ChildProcess, spawn } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { testId } from './helpers.ts'

const repo = resolve(import.meta.dirname, '../..')
const binary = join(repo, 'target/release/ferrobase')

// The copy of the example app that tests/global-setup.ts makes for the run.
function exampleApp(): string {
    const app = process.env.FERROBASE_TEST_APP
    if (!app) {
        throw new Error('FERROBASE_TEST_APP is not set: run the tests with vitest, which runs tests/global-setup.ts')
    }
    return app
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
    restart(): Promise<void>
}

interface Started {
    child: ChildProcess
    port: number
}

const START_DEADLINE_MS = 60_000

// The users that the client tests act as: `owner` is a relation to `users`, so each must exist. A user id is
// `testId(name)`. tests/rules.test.ts acts as dave (an admin), erin and frank.
const DEV_USERS = [testId('alice'), testId('bob'), `${testId('dave')}:admin`, testId('erin'), testId('frank')]

/** What a test can change in the server that it starts. */
export interface ServerOptions {
    /**
     * The least time between two runs of a dirty aggregate, in ms (the hidden flag `--aggregate-interval-ms`). Left out: the
     * server's own 250 ms. A test that waits for a live aggregate sets 0, so that it waits for a frame and not for a time.
     */
    aggregateIntervalMs?: number
}

function launch(dataDir: string, port: number, options: ServerOptions): Promise<Started> {
    const devUsers = DEV_USERS.flatMap((user) => ['--dev-user', user])
    const interval = options.aggregateIntervalMs === undefined ? [] : ['--aggregate-interval-ms', String(options.aggregateIntervalMs)]
    const child = spawn(binary, ['serve', '--app', exampleApp(), '--data', dataDir, '--port', String(port), '--insecure-dev-auth', ...interval, ...devUsers], {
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
    // The same port is needed after a restart, so that the client reconnects to the same url.
    const port = current.port
    return {
        url: `http://127.0.0.1:${port}`,
        wsUrl: `ws://127.0.0.1:${port}/ws`,
        async stop() {
            await terminate(current.child)
            rmSync(dataDir, { recursive: true, force: true })
        },
        async restart() {
            await terminate(current.child)
            current = await launch(dataDir, port, options)
        },
    }
}
