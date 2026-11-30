import { type ChildProcess, execFileSync, spawn } from 'node:child_process'
import { mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'

const repo = resolve(import.meta.dirname, '../..')
const binary = join(repo, 'target/release/ferrobase')

// The tests run against the committed example app, copied once per test process. Another change to
// example/ in the working tree, half done, would otherwise change what these tests build and serve.
const snapshotRoot = mkdtempSync(join(tmpdir(), 'ferrobase-example-'))
execFileSync('sh', ['-c', 'git archive HEAD example | tar -x -C "$1"', 'sh', snapshotRoot], { cwd: repo })
symlinkSync(join(repo, 'example/node_modules'), join(snapshotRoot, 'example/node_modules'))
const app = join(snapshotRoot, 'example')

// A test run must not leave a server behind, also when it is killed.
const running = new Set<ChildProcess>()
process.on('exit', () => {
    for (const child of running) {
        child.kill('SIGKILL')
    }
    rmSync(snapshotRoot, { recursive: true, force: true })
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

function launch(dataDir: string, port: number): Promise<Started> {
    const child = spawn(binary, ['serve', '--app', app, '--data', dataDir, '--port', String(port), '--insecure-dev-auth'], {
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

export async function startServer(): Promise<TestServer> {
    const dataDir = mkdtempSync(join(tmpdir(), 'ferrobase-test-'))
    let current = await launch(dataDir, 0)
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
            current = await launch(dataDir, port)
        },
    }
}
