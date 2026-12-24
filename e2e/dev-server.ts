import { execFile, execFileSync, spawn } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import type { Page } from '@playwright/test'
import { testHome } from './test-home'
import { testId } from './test-id'

// The harness of `e2e/dev.spec.ts`: `ferrobase dev` on a copy of a fixture of `e2e/` (`fixture-dev`, or
// `fixture-mounts` for `e2e/package-mounts.spec.ts`), its event lines (spec 5) as a stream that a test waits on, and
// the page events of the dev client (spec 6, seam 3).

const root = join(import.meta.dirname, '..')

/** A fixture app of `e2e/` that `startDev` copies. */
export type DevFixture = 'fixture-dev' | 'fixture-mounts'

/** The events of the JSON lines of `ferrobase dev` that a test waits for. */
type EventName = 'built' | 'failed' | 'backend' | 'applied'

export type DevServer = {
    /** The copy of the fixture that the server watches. */
    app: string
    url: string
    /** An access token of alice (`ferrobase auth token`), for the page of the fixture ({@link giveToken}). */
    token: string
    stop(): Promise<void>
    /** The next line of the event `name` that the server prints after this call. Make it before the file changes. */
    nextEvent(name: EventName): Promise<Record<string, unknown>>
}

/** `ferrobase dev` (the release binary, PATH one empty directory) on a copy of the fixture `fixture` of e2e/ at `port`,
 * after `edit` changed the copy. Resolves at the `ready` line. */
export async function startDev(fixture: DevFixture, port: number, flags: string[], edit?: (app: string) => void): Promise<DevServer> {
    const work = mkdtempSync(join(tmpdir(), 'ferrobase-dev-'))
    // As start-server.sh: PATH is one empty directory, so no JS runtime is in reach of the server.
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    const remove = () => {
        rmSync(work, { recursive: true, force: true })
        rmSync(emptyPath, { recursive: true, force: true })
    }
    try {
        return await startIn(join(import.meta.dirname, fixture), work, emptyPath, port, flags, remove, edit)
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

/** The body of `startDev` on the fixture directory `fixture`, in its two directories; `remove` deletes them. A failure
 * stops the server first. */
async function startIn(
    fixture: string,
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
    const data = join(work, 'data')
    const binary = join(root, 'target/release/ferrobase')
    const env = { ...testHome(), PATH: emptyPath }
    // The user of the page, made while no server runs (the direct path). Each client signs in (part 1c).
    execFileSync(
        binary,
        ['auth', 'create-user', '--data', data, '--app', app, '--public-url', `http://127.0.0.1:${port}`, '--id', testId('alice')].concat([
            '--email',
            'alice@example.test',
            '--role',
            'member',
            '--name',
            'Alice',
            '--password-stdin',
        ]),
        { env, input: `${ALICE_PASSWORD}\n`, stdio: ['pipe', 'ignore', 'pipe'] }
    )
    // An access token lives the longest time that the setting allows (an hour): a spec keeps one server and one token
    // for all its tests, and a page connects again with the same token after each backend restart.
    const args = ['dev', '--app', app, '--data', data, '--port', String(port), '--set', 'auth.accessTokenSeconds=3600', ...flags]
    const child = spawn(binary, args, {
        env,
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
    let token: string
    try {
        url = String((await ready).url)
        // Through the control socket of the running server.
        token = await accessToken(binary, data, env)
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
        token,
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

const ALICE_PASSWORD = 'alice example password 1'

/** An access token of alice: `ferrobase auth token --json` against the running server of `data`. */
function accessToken(binary: string, data: string, env: Record<string, string>): Promise<string> {
    return new Promise((resolve, reject) => {
        execFile(binary, ['auth', 'token', '--data', data, '--user', testId('alice'), '--json'], { env }, (error, stdout, stderr) => {
            if (error !== null) {
                reject(new Error(`ferrobase auth token failed: ${error.message} ${stderr}`))
                return
            }
            const answer = JSON.parse(stdout) as { ok: boolean; result?: { accessToken?: unknown } }
            if (!answer.ok || typeof answer.result?.accessToken !== 'string') {
                reject(new Error(`ferrobase auth token gave no access token: ${stdout}`))
                return
            }
            resolve(answer.result.accessToken)
        })
    })
}

/**
 * Gives the page the access token of `dev` before each load: `lib/db.ts` of the fixture reads the global
 * `__ferrobaseE2eToken` for the `hello` of its connection. Call it once, before the page opens.
 */
export async function giveToken(page: Page, dev: DevServer): Promise<void> {
    await page.addInitScript((token) => {
        ;(globalThis as unknown as { __ferrobaseE2eToken: string }).__ferrobaseE2eToken = token
    }, dev.token)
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
