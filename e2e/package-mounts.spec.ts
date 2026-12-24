import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import { cpSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test, type Page } from '@playwright/test'
import { type DevServer, startDev } from './dev-server'
import { createUsers, signInOnForm } from './sign-in'
import { testHome } from './test-home'

// The mounts of package routes (docs/plans/2026-12-22-package-mounts.md, Task 3; TinyCld gap G33): e2e/fixture-mounts
// has `ferrobase.packageRoutes` `{ dir: "a/(app)", publicDir: "p" }`. The page `packages/notes/routes/x.tsx` opens at
// `/a/notes/x` inside the layouts of `app/`, `app/a/` and `app/a/(app)/` (the session gate); the public page
// `packages/notes/public-routes/share/[id].tsx` opens at `/p/notes/share/1` inside the layouts of `app/` and `app/p/`,
// with no session. Once on the built app (`ferrobase build`, then `ferrobase serve --prebuilt`, as
// generated-app.spec.ts) and once in dev web (`ferrobase dev`, e2e/dev-server.ts). Native has no render harness in CI:
// the layout chains of native and dev native are checked in crates/ferrobase-build/tests/client_routes.rs.

const root = join(import.meta.dirname, '..')
const binary = join(root, 'target/release/ferrobase')
const base = Number(process.env.FERROBASE_E2E_PORT ?? '4200')
const builtPort = base + 14
const fixture = join(import.meta.dirname, 'fixture-mounts')

let server: ChildProcess | undefined
let work: string | undefined
let dev: DevServer | undefined

/** `ferrobase build` of a copy of the fixture, then `ferrobase serve --prebuilt` of the output at `builtPort`, with the
 * user alice. Resolves at the `ready` line. */
async function startBuilt(): Promise<void> {
    work = mkdtempSync(join(tmpdir(), 'ferrobase-mounts-'))
    const app = join(work, 'app')
    const web = join(work, 'web')
    const data = join(work, 'data')
    cpSync(fixture, app, { recursive: true })
    symlinkSync(join(root, 'example/node_modules'), join(app, 'node_modules'))
    // As start-server.sh: PATH is one empty directory, so no JS runtime is in reach of the build or the server.
    const emptyPath = mkdtempSync(join(work, 'path-'))
    const env = { ...testHome(), PATH: emptyPath }
    createUsers(binary, data, env, ['alice'])
    execFileSync(binary, ['build', '--app', app, '--out', web], { env, stdio: 'pipe' })
    const args = ['serve', '--app', app, '--data', data, '--port', String(builtPort), '--public-url', `http://127.0.0.1:${builtPort}`, '--prebuilt', web]
    const child = spawn(binary, args, { env, stdio: ['ignore', 'pipe', 'pipe'] })
    server = child
    let log = ''
    child.stderr!.on('data', (chunk) => (log += chunk))
    await new Promise<void>((resolve, reject) => {
        child.once('exit', (code) => reject(new Error(`ferrobase serve exited with ${code}:\n${log}`)))
        child.once('error', (error) => reject(new Error(`ferrobase serve did not start: ${error.message}`)))
        createInterface({ input: child.stdout! }).on('line', (line) => {
            if (line.includes('"event":"ready"')) resolve()
        })
    })
}

test.beforeAll(async () => {
    test.setTimeout(600_000)
    await startBuilt()
    dev = await startDev('fixture-mounts', base + 15, [])
})

// Also after a failed or timed-out beforeAll: each server stops, and its copy of the fixture goes.
test.afterAll(async () => {
    if (server && server.pid !== undefined && server.exitCode === null && server.signalCode === null) {
        const exited = new Promise((resolve) => server!.once('exit', resolve))
        server.kill('SIGTERM')
        await exited
    }
    if (work) rmSync(work, { recursive: true, force: true })
    await dev?.stop()
})

/** The URL of the server of `mode`. */
function urlOf(mode: 'built' | 'dev'): string {
    if (mode === 'built') return `http://127.0.0.1:${builtPort}`
    if (dev === undefined) throw new Error('the dev server did not start')
    return dev.url
}

/** Signs in as alice: a signed-out visit of a page below `a/(app)` goes to the sign-in page (the session gate). */
async function signIn(page: Page, url: string) {
    await page.goto(`${url}/a/notes/x`)
    await expect(page).toHaveURL(`${url}/sign-in`)
    await expect(page.getByText('MARKER_X')).toHaveCount(0)
    await signInOnForm(page, 'alice')
    await expect(page.getByTestId('signed-in')).toBeVisible()
}

for (const mode of ['built', 'dev'] as const) {
    test(`${mode}: a package page opens at /a/notes/x inside the layouts of the shell`, async ({ page }) => {
        const url = urlOf(mode)
        await signIn(page, url)
        await page.goto(`${url}/a/notes/x`)
        await expect(page.getByTestId('layout-root').getByTestId('layout-a').getByTestId('layout-app').getByText('MARKER_X')).toBeVisible()
        await expect(page).toHaveURL(`${url}/a/notes/x`)
    })

    test(`${mode}: a public page opens at /p/notes/share/1 with no session and no session layout`, async ({ page }) => {
        const url = urlOf(mode)
        await page.goto(`${url}/p/notes/share/1`)
        await expect(page.getByTestId('layout-root').getByTestId('layout-p').getByText('MARKER_SHARE')).toBeVisible()
        await expect(page.getByTestId('layout-app')).toHaveCount(0)
        await expect(page).toHaveURL(`${url}/p/notes/share/1`)
    })
}
