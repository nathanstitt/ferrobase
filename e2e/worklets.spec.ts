import { spawn, type ChildProcess } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test, type Page } from '@playwright/test'
import { testHome } from './test-home'

// The Reanimated worklets transform of the web build (docs/plans/2026-12-22-web-worklets.md, Task 4; TinyCld gap
// G52): the page app/drag.tsx of e2e/fixture-worklets, built by `ferrobase serve` and by `ferrobase dev` (the release
// binary). The page has the mechanics of a drag of react-native-drax: a pan gesture writes a shared value, and a
// built file of a package (fixture-worklets/modules/drag-style, as drax's `useViewStyles`) gives the style through
// `useAnimatedStyle` with no dependency array. Without the transform, the dev build shows an error page ("used
// without a dependency array") and the production build does not move the row while the mouse holds it.
//
// node_modules of each copy: a link to each entry of e2e-native/fixture/node_modules (real react-native-web,
// Reanimated 4.8, worklets 0.14 and gesture-handler 3.5; `pnpm install --frozen-lockfile` in that fixture first), and
// a copy of drag-style, so that its real path is in the app and its imports resolve from the app.

const root = join(import.meta.dirname, '..')
const base = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const fixture = join(import.meta.dirname, 'fixture-worklets')
const nativeModules = join(root, 'e2e-native/fixture/node_modules')

type Server = { server: ChildProcess; work: string; url: string }

/** `ferrobase <command>` (the release binary) on a copy of the fixture at `port`. Resolves at the `ready` line. */
async function start(command: 'serve' | 'dev', port: number): Promise<Server> {
    const work = mkdtempSync(join(tmpdir(), `ferrobase-worklets-${command}-`))
    const app = join(work, 'app')
    cpSync(fixture, app, { recursive: true, filter: (path) => path !== join(fixture, 'modules') })
    const modules = join(app, 'node_modules')
    mkdirSync(modules)
    for (const name of readdirSync(nativeModules)) symlinkSync(join(nativeModules, name), join(modules, name))
    cpSync(join(fixture, 'modules/drag-style'), join(modules, 'drag-style'), { recursive: true })
    // As start-server.sh: PATH is one empty directory, so no JS runtime is in reach of the server.
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    const args = [command, '--app', app, '--data', join(work, 'data'), '--port', String(port)]
    if (command === 'serve') args.push('--public-url', `http://localhost:${port}`)
    const server = spawn(join(root, 'target/release/ferrobase'), args, {
        env: { ...testHome(), PATH: emptyPath },
        stdio: ['ignore', 'pipe', 'pipe'],
    })
    // The log goes to the error message if the server stops before it listens.
    let log = ''
    server.stderr!.on('data', (chunk) => (log += chunk))
    // The server prints one JSON line when it listens.
    await new Promise<void>((resolve, reject) => {
        server.once('exit', (code) => reject(new Error(`ferrobase ${command} exited with ${code}:\n${log}`)))
        createInterface({ input: server.stdout! }).on('line', (line) => {
            if (line.includes('"event":"ready"')) resolve()
        })
    })
    rmSync(emptyPath, { recursive: true, force: true })
    return { server, work, url: `http://127.0.0.1:${port}` }
}

async function stop({ server, work }: Server) {
    if (server.exitCode === null && server.signalCode === null) {
        const exited = new Promise((resolve) => server.once('exit', resolve))
        server.kill('SIGTERM')
        await exited
    }
    rmSync(work, { recursive: true, force: true })
}

let production: Server
let dev: Server

test.beforeAll(async () => {
    test.setTimeout(300_000)
    production = await start('serve', base + 9)
    dev = await start('dev', base + 13)
})

test.afterAll(async () => {
    if (production) await stop(production)
    if (dev) await stop(dev)
})

/** Collects console errors and page errors of `page`. */
function watch(page: Page): string[] {
    const problems: string[] = []
    page.on('console', (message) => {
        if (message.type() === 'error') problems.push(message.text())
    })
    page.on('pageerror', (error) => problems.push(error.message))
    return problems
}

/** A mouse drag of the row: down at its centre, 20 moves to 120 px below, and (with the button still held) the row's
 * top moves down with the mouse. Then the mouse comes up. */
async function dragAndHold(page: Page) {
    const row = page.getByTestId('drag-row')
    await expect(row).toBeVisible()
    const before = (await row.boundingBox())!
    const x = before.x + before.width / 2
    const y = before.y + before.height / 2
    await page.mouse.move(x, y)
    await page.mouse.down()
    for (let n = 1; n <= 20; n++) await page.mouse.move(x, y + 6 * n)
    await expect.poll(async () => (await row.boundingBox())!.y - before.y).toBeGreaterThan(60)
    await page.mouse.up()
}

/** The button of the app code doubles the box's width (50 px to 100 px). */
async function grow(page: Page) {
    const box = page.getByTestId('grow-box')
    await expect(box).toHaveCSS('width', '50px')
    await page.getByTestId('grow').click()
    await expect(box).toHaveCSS('width', '100px')
}

test('production: the row moves while the mouse holds it, and the box grows', async ({ page }) => {
    const problems = watch(page)
    await page.goto(`${production.url}/drag`)
    await expect(page.getByTestId('drag-ready')).toBeVisible()
    await dragAndHold(page)
    await grow(page)
    expect(problems).toEqual([])
})

test('dev: the route renders with no dependency-array error, the row moves while held, and the box grows', async ({ page }) => {
    const problems = watch(page)
    await page.goto(`${dev.url}/drag`)
    await expect(page.getByTestId('drag-ready')).toBeVisible()
    await dragAndHold(page)
    await grow(page)
    expect(problems).toEqual([])
})
