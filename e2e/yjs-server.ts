// `ferrobase test-server` on a copy of e2e/fixture-yjs with a low decode limit of Yjs updates, for
// e2e/yjs-refused.spec.ts. PATH is one empty directory and HOME is not the real one, as in start-server.sh.

import { execFileSync, spawn } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { testHome } from './test-home'

const root = join(import.meta.dirname, '..')
const binary = join(root, 'target/release/ferrobase')

export interface YjsTestServer {
    url: string
    /** Stops the server by the end of its stdin, and removes the copy of the app. */
    remove(): Promise<void>
}

export async function startYjsServer(maxStructs: number): Promise<YjsTestServer> {
    const work = mkdtempSync(join(tmpdir(), 'ferrobase-yjs-test-'))
    const emptyPath = join(work, 'path')
    const app = join(work, 'app')
    mkdirSync(emptyPath)
    cpSync(join(import.meta.dirname, 'fixture-yjs'), app, { recursive: true })
    mkdirSync(join(app, 'node_modules'))
    for (const name of readdirSync(join(root, 'example/node_modules'))) {
        symlinkSync(join(root, 'example/node_modules', name), join(app, 'node_modules', name))
    }
    const env = { ...testHome(), PATH: emptyPath }
    execFileSync(binary, ['migrate', 'generate', '--app', app, '--package', 'docs', '--name', 'init'], { env, stdio: ['ignore', 'ignore', 'pipe'] })
    const args = ['test-server', '--app', app, '--test-yjs-max-structs', String(maxStructs)]
    const child = spawn(binary, args, { env, stdio: ['pipe', 'pipe', 'pipe'] })
    const exited = new Promise<void>((resolve) => child.once('exit', () => resolve()))
    const remove = async () => {
        child.stdin.end()
        await exited
        rmSync(work, { recursive: true, force: true })
    }
    let log = ''
    child.stderr.on('data', (chunk) => (log = (log + chunk).slice(-8192)))
    try {
        const url = await new Promise<string>((resolve, reject) => {
            child.once('exit', (code, signal) => reject(new Error(`test-server ended (${code ?? signal}) before its ready line:\n${log}`)))
            createInterface({ input: child.stdout }).on('line', (line) => {
                try {
                    const event = JSON.parse(line) as { event?: string; url?: string }
                    if (event.event === 'ready' && event.url !== undefined) resolve(event.url)
                } catch {
                    // A line that is no JSON is not the ready line.
                }
            })
        })
        return { url: url.replace(/\/$/, ''), remove }
    } catch (error) {
        await remove()
        throw error
    }
}
