// `ferrobase serve` on a copy of e2e/fixture-yjs, for e2e/yjs.spec.ts: a server that can stop and start again on the
// same data directory and port. PATH is one empty directory and HOME is not the real one, as in start-server.sh.

import { type ChildProcess, execFileSync, spawn } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { testHome } from './test-home'
import { testId } from './test-id'

const root = join(import.meta.dirname, '..')
const binary = join(root, 'target/release/ferrobase')

export const EMAIL = 'alice@example.test'
export const PASSWORD = 'alice example password 1'

export interface YjsServer {
    port: number
    data: string
    stop(): Promise<void>
    start(): Promise<void>
    /** Stops the server and removes its directories. */
    remove(): Promise<void>
}

export async function startYjsServer(flags: string[] = []): Promise<YjsServer> {
    const work = mkdtempSync(join(tmpdir(), 'ferrobase-yjs-'))
    const emptyPath = join(work, 'path')
    const app = join(work, 'app')
    const data = join(work, 'data')
    mkdirSync(emptyPath)
    cpSync(join(import.meta.dirname, 'fixture-yjs'), app, { recursive: true })
    mkdirSync(join(app, 'node_modules'))
    for (const name of readdirSync(join(root, 'example/node_modules'))) {
        symlinkSync(join(root, 'example/node_modules', name), join(app, 'node_modules', name))
    }
    const env = { ...testHome(), PATH: emptyPath }
    execFileSync(binary, ['migrate', 'generate', '--app', app, '--package', 'docs', '--name', 'init'], { env, stdio: ['ignore', 'ignore', 'pipe'] })
    const user = ['--id', testId('alice'), '--email', EMAIL, '--role', 'member', '--name', 'Alice', '--password-stdin']
    execFileSync(binary, ['auth', 'create-user', '--data', data, '--app', app, '--public-url', 'http://localhost', ...user], {
        env,
        input: `${PASSWORD}\n`,
        stdio: ['pipe', 'ignore', 'pipe'],
    })

    let child: ChildProcess | null = null
    let port = 0
    const start = async () => {
        const args = ['serve', '--app', app, '--data', data, '--port', String(port), '--public-url', 'http://localhost', ...flags]
        const made = spawn(binary, args, { env, stdio: ['ignore', 'pipe', 'pipe'] })
        child = made
        let log = ''
        made.stderr.on('data', (chunk) => (log = (log + chunk).slice(-8192)))
        port = await new Promise<number>((resolve, reject) => {
            made.once('exit', (code, signal) => reject(new Error(`ferrobase serve ended (${code ?? signal}) before its ready line:\n${log}`)))
            createInterface({ input: made.stdout }).on('line', (line) => {
                const event = JSON.parse(line) as { event?: string; url?: string }
                if (event.event === 'ready' && event.url !== undefined) resolve(Number(new URL(event.url).port))
            })
        })
    }
    const stop = async () => {
        const running = child
        child = null
        if (running === null || running.exitCode !== null || running.signalCode !== null) return
        const exited = new Promise((resolve) => running.once('exit', resolve))
        running.kill('SIGTERM')
        await exited
    }
    const remove = async () => {
        await stop()
        rmSync(work, { recursive: true, force: true })
    }
    try {
        await start()
    } catch (error) {
        await remove()
        throw error
    }
    return {
        get port() {
            return port
        },
        data,
        stop,
        start,
        remove,
    }
}
