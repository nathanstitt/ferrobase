import { spawn } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import type { Page } from '@playwright/test'
import { testId } from './test-id'

// The harness of `e2e/dev.spec.ts`: `ferrobase dev` on a copy of `e2e/fixture-dev`, its event lines (spec 5) as a
// stream that a test waits on, and the page events of the dev client (spec 6, seam 3).

const root = join(import.meta.dirname, '..')
const fixture = join(import.meta.dirname, 'fixture-dev')

/** The events of the JSON lines of `ferrobase dev` that a test waits for. */
type EventName = 'built' | 'failed' | 'backend' | 'applied'

export type DevServer = {
    /** The copy of the fixture that the server watches. */
    app: string
    url: string
    stop(): Promise<void>
    /** The next line of the event `name` that the server prints after this call. Make it before the file changes. */
    nextEvent(name: EventName): Promise<Record<string, unknown>>
}

/** `ferrobase dev` (the release binary, PATH one empty directory) on a copy of e2e/fixture-dev at `port`, after `edit`
 * changed the copy. Resolves at the `ready` line. */
export async function startDev(port: number, flags: string[], edit?: (app: string) => void): Promise<DevServer> {
    const work = mkdtempSync(join(tmpdir(), 'ferrobase-dev-'))
    // As start-server.sh: PATH is one empty directory, so no JS runtime is in reach of the server.
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    const remove = () => {
        rmSync(work, { recursive: true, force: true })
        rmSync(emptyPath, { recursive: true, force: true })
    }
    try {
        return await startIn(work, emptyPath, port, flags, remove, edit)
    } catch (error) {
        // A start that failed leaves no copy of the fixture behind (review 26).
        remove()
        throw error
    }
}

/** `node_modules` of `app`: a link to each entry of the example's, and `tailwindcss` of the uniwind fixture of the build
 * crate (the stylesheet of the fixture has Tailwind), as the Rust harness `crates/ferrobase/tests/common/dev.rs` does. */
function linkModules(app: string) {
    const modules = join(app, 'node_modules')
    mkdirSync(modules)
    for (const name of readdirSync(join(root, 'example/node_modules'))) {
        symlinkSync(join(root, 'example/node_modules', name), join(modules, name))
    }
    symlinkSync(join(root, 'crates/ferrobase-build/tests/fixture-uniwind/node_modules/tailwindcss'), join(modules, 'tailwindcss'))
}

/** The body of `startDev` in its two directories; `remove` deletes them. A failure stops the server first. */
async function startIn(
    work: string,
    emptyPath: string,
    port: number,
    flags: string[],
    remove: () => void,
    edit?: (app: string) => void
): Promise<DevServer> {
    const app = join(work, 'app')
    cpSync(fixture, app, { recursive: true })
    linkModules(app)
    edit?.(app)
    const args = ['dev', '--app', app, '--data', join(work, 'data'), '--port', String(port), '--insecure-dev-auth', '--dev-user', testId('alice'), ...flags]
    const child = spawn(join(root, 'target/release/ferrobase'), args, {
        env: { HOME: process.env.HOME, PATH: emptyPath },
        stdio: ['ignore', 'pipe', 'pipe'],
    })
    // The log goes into the error message when the server ends before its ready line.
    let log = ''
    child.stderr!.on('data', (chunk) => (log += chunk))
    const waiters: { name: string; resolve: (event: Record<string, unknown>) => void }[] = []
    const exited = new Promise<void>((resolve) => child.once('exit', () => resolve()))
    const ready = new Promise<Record<string, unknown>>((resolve, reject) => {
        child.once('exit', (code, signal) => reject(new Error(`ferrobase dev ended (${code ?? signal}) before its ready line:\n${log}`)))
        createInterface({ input: child.stdout! }).on('line', (line) => {
            const event = JSON.parse(line) as Record<string, unknown>
            if (event.event === 'ready') {
                resolve(event)
                return
            }
            // Each waiter of this event's name gets it; the others wait on.
            const matched = waiters.filter((waiter) => waiter.name === event.event)
            for (const waiter of matched) {
                waiters.splice(waiters.indexOf(waiter), 1)
                waiter.resolve(event)
            }
        })
    })
    let url: string
    try {
        url = String((await ready).url)
    } catch (error) {
        if (child.exitCode === null && child.signalCode === null) {
            child.kill('SIGTERM')
            await exited
        }
        throw error
    }
    return {
        app,
        url,
        nextEvent(name) {
            return new Promise((resolve) => waiters.push({ name, resolve }))
        },
        async stop() {
            if (child.exitCode === null && child.signalCode === null) {
                child.kill('SIGTERM')
                await exited
            }
            remove()
        },
    }
}

/** The listeners of the `ferrobase:dev` events of each page that `watchDevEvents` set up. */
const applied = new WeakMap<Page, ((detail: { build: number; result: string }) => void)[]>()

/** Sets up the `ferrobase:dev` events of `page` for `nextApplied`. Call it once, before the page opens. */
export async function watchDevEvents(page: Page): Promise<void> {
    if (applied.has(page)) return
    const listeners: ((detail: { build: number; result: string }) => void)[] = []
    applied.set(page, listeners)
    await page.exposeBinding('__ferrobaseDevApplied', (_source, detail: { build: number; result: string }) => {
        for (const listener of listeners.splice(0)) listener(detail)
    })
    await page.addInitScript(() => {
        window.addEventListener('ferrobase:dev', (event) => {
            const binding = (window as unknown as { __ferrobaseDevApplied: (detail: unknown) => void }).__ferrobaseDevApplied
            binding((event as CustomEvent).detail)
        })
    })
}

/** A promise of the next `ferrobase:dev` event of the page (after `watchDevEvents`). Make it before the file changes:
 * the listener is in place when this returns. */
export function nextApplied(page: Page): Promise<{ build: number; result: string }> {
    const listeners = applied.get(page)
    if (!listeners) throw new Error('nextApplied needs watchDevEvents(page) before the page opens')
    return new Promise((resolve) => listeners.push(resolve))
}

/** A promise of the next full load of the page. Make it before the file changes. */
export function nextLoad(page: Page): Promise<void> {
    return page.waitForEvent('load').then(() => undefined)
}

/** A promise of the next `ready` frame of a dev socket of the page: the server then knows the page. Make it before the
 * page opens or loads again. */
export function nextReadyFrame(page: Page): Promise<void> {
    return new Promise((resolve) => {
        const onSocket = (socket: import('@playwright/test').WebSocket) => {
            if (!socket.url().endsWith('/__ferrobase/dev/ws')) return
            socket.on('framereceived', (frame) => {
                if (typeof frame.payload === 'string' && JSON.parse(frame.payload).t === 'ready') {
                    page.off('websocket', onSocket)
                    resolve()
                }
            })
        }
        page.on('websocket', onSocket)
    })
}
