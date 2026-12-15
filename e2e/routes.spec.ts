import { spawn, type ChildProcess } from 'node:child_process'
import { cpSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test, type Page } from '@playwright/test'
import { testHome, writeNotesManifest } from './test-home'

// One's file routes in the production web build (docs/specs/2026-12-01-build-5a-web-build-design.md,
// sections 5 and 11): each route file is a lazy chunk, and every route kind opens by a link and by a
// direct load. `ferrobase serve` (the release binary) builds and serves a copy of
// crates/ferrobase-build/tests/fixture-routes, with the example's node_modules.
//
// On link intent One's client asks for `<url>_<key>_preload.js`, `<url>_<key>_preload_css.js` and
// `<url>_<key>_vxrn_loader.js` under /assets/ (one/src/router/router.ts, doPreload). `ferrobase serve`
// answers them as One's server does; the tests check that each gets a 200 JavaScript module.

const root = join(import.meta.dirname, '..')
const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200') + 1
const base = `http://127.0.0.1:${port}`
const artifact = /_(preload|preload_css|vxrn_loader)\.js$/

let server: ChildProcess
let work: string

test.beforeAll(async () => {
    test.setTimeout(300_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-routes-'))
    const app = join(work, 'app')
    cpSync(join(root, 'crates/ferrobase-build/tests/fixture-routes'), app, { recursive: true })
    writeNotesManifest(app)
    symlinkSync(join(root, 'example/node_modules'), join(app, 'node_modules'))
    // As start-server.sh: PATH is one empty directory, so no JS runtime is in reach of the server.
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    const args = ['serve', '--app', app, '--data', join(work, 'data'), '--port', String(port), '--public-url', `http://localhost:${port}`]
    server = spawn(join(root, 'target/release/ferrobase'), args, {
        env: { ...testHome(), PATH: emptyPath },
        stdio: ['ignore', 'pipe', 'pipe'],
    })
    // The log goes to the error message if the server stops before it listens.
    let log = ''
    server.stderr!.on('data', (chunk) => (log += chunk))
    // The server prints one JSON line when it listens.
    await new Promise<void>((resolve, reject) => {
        server.once('exit', (code) => reject(new Error(`ferrobase serve exited with ${code}:\n${log}`)))
        createInterface({ input: server.stdout! }).on('line', (line) => {
            if (line.includes('"event":"ready"')) resolve()
        })
    })
})

test.afterAll(async () => {
    if (server && server.exitCode === null) {
        const exited = new Promise((resolve) => server.once('exit', resolve))
        server.kill()
        await exited
    }
    rmSync(work, { recursive: true, force: true })
})

/** The chunk file under assets/ whose code has `marker`. */
function chunkWith(marker: string): string {
    const assets = join(work, 'data/build/assets')
    const names = readdirSync(assets).filter((name) => readFileSync(join(assets, name), 'utf8').includes(marker))
    expect(names, `exactly one chunk has ${marker}`).toHaveLength(1)
    return `/assets/${names[0]}`
}

/** Records the request paths of `page`, its console and page errors, its failed requests, and One's artifact responses. */
function watch(page: Page) {
    const requested: string[] = []
    const errors: string[] = []
    const failed: string[] = []
    const artifacts: { path: string; status: number; type: string }[] = []
    page.on('request', (request) => requested.push(new URL(request.url()).pathname))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('requestfailed', (request) => failed.push(`${request.url()}: ${request.failure()?.errorText}`))
    page.on('response', (response) => {
        const path = new URL(response.url()).pathname
        if (response.status() >= 400) failed.push(`${path}: ${response.status()}`)
        if (artifact.test(path)) artifacts.push({ path, status: response.status(), type: response.headers()['content-type'] ?? '' })
    })
    return { requested, errors, failed, artifacts }
}

test('a route chunk is fetched only when its route opens by a link', async ({ page }) => {
    const { requested, errors, failed, artifacts } = watch(page)
    await page.goto(`${base}/`)
    await expect(page.getByText('MARKER_ROOT_LAYOUT')).toBeVisible()
    await expect(page.getByText('MARKER_HOME_PAGE')).toBeVisible()
    const notePage = chunkWith('MARKER_NOTE_PAGE')
    const notesLayout = chunkWith('MARKER_NOTES_LAYOUT')
    expect(notePage).toMatch(/^\/assets\/route-notes-id-/)
    expect(notesLayout).toMatch(/^\/assets\/route-notes-layout-/)
    expect(requested).toContain(chunkWith('MARKER_ROOT_LAYOUT'))
    expect(requested).toContain(chunkWith('MARKER_HOME_PAGE'))
    expect(requested).not.toContain(notePage)
    expect(requested).not.toContain(notesLayout)
    expect(requested).not.toContain(chunkWith('MARKER_NOTES_INDEX'))

    await page.getByText('open note 7').click()
    await expect(page.getByText('MARKER_NOTE_PAGE id=7')).toBeVisible()
    await expect(page.getByText('MARKER_NOTES_LAYOUT')).toBeVisible()
    await expect(page.getByText('collection=notes')).toBeVisible()
    expect(page.url()).toBe(`${base}/notes/7`)
    expect(requested).toContain(notePage)
    expect(requested).toContain(notesLayout)
    // One's preload (one/src/router/useViteRoutes.tsx, preloadRouteModules) also loads every route
    // whose path is a prefix of the target, so `notes/index.tsx` comes with `/notes/7`.

    // One's three artifacts for /notes/7, each a 200 JavaScript module.
    for (const kind of ['_preload.js', '_preload_css.js', '_vxrn_loader.js']) {
        expect(artifacts.map((a) => a.path).some((path) => path.startsWith('/assets/notes_7_') && path.endsWith(kind)), kind).toBe(true)
    }
    for (const { path, status, type } of artifacts) {
        expect(status, path).toBe(200)
        expect(type, path).toContain('javascript')
    }
    expect(failed).toEqual([])
    expect(errors).toEqual([])
})

/** Each route kind by a direct load: the texts that must show, and a marker whose chunk must not load. */
const directLoads: [string, string[], string][] = [
    ['/notes/7', ['MARKER_ROOT_LAYOUT', 'MARKER_NOTES_LAYOUT', 'MARKER_NOTE_PAGE id=7'], 'MARKER_HOME_PAGE'],
    ['/notes', ['MARKER_NOTES_LAYOUT', 'MARKER_NOTES_INDEX', 'MARKER_SHARED_COMPONENT'], 'MARKER_NOTE_PAGE'],
    ['/about', ['MARKER_ROOT_LAYOUT', 'MARKER_ABOUT_PAGE', 'MARKER_SHARED_COMPONENT'], 'MARKER_NOTES_LAYOUT'],
    ['/files/a/b/c', ['MARKER_FILES_PAGE rest=a/b/c'], 'MARKER_NOTE_PAGE'],
    ['/platform', ['MARKER_PLATFORM_WEB'], 'MARKER_PLATFORM_DEFAULT'],
    ['/no/such/page', ['MARKER_NOT_FOUND'], 'MARKER_NOTE_PAGE'],
]

for (const [path, texts, absent] of directLoads) {
    test(`a direct load of ${path} renders its route and layouts`, async ({ page }) => {
        const { requested, errors, failed } = watch(page)
        await page.goto(`${base}${path}`)
        for (const text of texts) {
            await expect(page.getByText(text)).toBeVisible()
        }
        expect(requested).not.toContain(chunkWith(absent))
        expect(failed).toEqual([])
        expect(errors).toEqual([])
    })
}

// Two route files for the same URLs, which One accepts: one name in two groups, and two dynamic
// names in one directory. The table gives One the keys of its own glob, so One's router chooses;
// these tests pin its choice (the first file of each pair), so that a One upgrade that changes it
// fails here. The build warns that the other file is never opened by a URL.
const sharedUrls: [string, string, string][] = [
    ['/twin', 'MARKER_TWIN_A', 'MARKER_TWIN_B'],
    ['/items/5', 'MARKER_ITEM_ID', 'MARKER_ITEM_SLUG'],
]

for (const [path, shown, hidden] of sharedUrls) {
    test(`One opens one route of the two for ${path}`, async ({ page }) => {
        const { requested, errors, failed } = watch(page)
        await page.goto(`${base}${path}`)
        await expect(page.getByText(shown)).toBeVisible()
        await expect(page.getByText(hidden)).toHaveCount(0)
        expect(requested).not.toContain(chunkWith(hidden))
        expect(failed).toEqual([])
        expect(errors).toEqual([])
    })
}
