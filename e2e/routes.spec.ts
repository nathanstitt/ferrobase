import { readdirSync, readFileSync, existsSync } from 'node:fs'
import { createServer, type Server } from 'node:http'
import { extname, join } from 'node:path'
import { expect, test, type Page } from '@playwright/test'

// Fact A of the production web build (docs/specs/2026-12-01-build-5a-web-build-design.md, section 11):
// One's router loads each route file as a lazy chunk. The web build of
// crates/ferrobase-build/tests/fixture-routes is written by `cargo test -p ferrobase-build --test facts`,
// which CI runs before this file. A tiny static server here serves it, as `ferrobase serve` serves a web
// build: the file if it exists, 404 under /assets/, index.html for any other path.
//
// One's client also asks, for each route that a link is about to open, for three files that an SPA build
// does not have: `<route>_<key>_preload.js`, `<route>_<key>_preload_css.js` and `<route>_<key>_vxrn_loader.js`
// (one/src/router/router.ts, doPreload). One's own server answers each with a small 200 module when the
// file does not exist (one/src/server/oneServe.ts, the `app.get('*')` handler near its end). With a 404 the
// page logs console errors. The server here gives the same answers as One's.
const emptyArtifacts: [RegExp, string][] = [
    [/_\d+_preload\.js$/, ''],
    [/_\d+_preload_css\.js$/, 'export default Promise.resolve()'],
    [/_vxrn_loader\.js$/, 'export function loader() { return undefined }'],
]

const dir = join(import.meta.dirname, '../target/tmp/fixture-routes-web')
const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200') + 1
const base = `http://127.0.0.1:${port}`
const types: Record<string, string> = { '.js': 'text/javascript', '.html': 'text/html', '.css': 'text/css' }

let server: Server

test.beforeAll(async () => {
    if (!existsSync(join(dir, 'index.html'))) {
        throw new Error(`no build in ${dir}: run cargo test -p ferrobase-build --test facts first`)
    }
    server = createServer((request, response) => {
        const path = decodeURIComponent(new URL(request.url ?? '/', base).pathname)
        const file = join(dir, path)
        const artifact = emptyArtifacts.find(([pattern]) => pattern.test(path))
        if (artifact && !existsSync(file)) {
            response.writeHead(200, { 'content-type': 'text/javascript' })
            response.end(artifact[1])
        } else if (file.startsWith(dir) && path !== '/' && existsSync(file)) {
            response.writeHead(200, { 'content-type': types[extname(file)] ?? 'application/octet-stream' })
            response.end(readFileSync(file))
        } else if (path.startsWith('/assets/')) {
            response.writeHead(404)
            response.end()
        } else {
            response.writeHead(200, { 'content-type': 'text/html' })
            response.end(readFileSync(join(dir, 'index.html')))
        }
    })
    await new Promise<void>((resolve) => server.listen(port, '127.0.0.1', resolve))
})

test.afterAll(async () => {
    await new Promise((resolve) => server.close(resolve))
})

/** The chunk file under assets/ whose code has `marker`. */
function chunkWith(marker: string): string {
    const names = readdirSync(join(dir, 'assets')).filter((name) => readFileSync(join(dir, 'assets', name), 'utf8').includes(marker))
    expect(names, `exactly one chunk has ${marker}`).toHaveLength(1)
    return `/assets/${names[0]}`
}

/** Records the paths of the requests of `page` and its console errors and page errors. */
function watch(page: Page) {
    const requested: string[] = []
    const errors: string[] = []
    page.on('request', (request) => requested.push(new URL(request.url()).pathname))
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    page.on('pageerror', (error) => errors.push(error.message))
    return { requested, errors }
}

test('a route chunk is fetched only when its route opens by a link', async ({ page }) => {
    const { requested, errors } = watch(page)
    await page.goto(`${base}/`)
    await expect(page.getByText('MARKER_ROOT_LAYOUT')).toBeVisible()
    await expect(page.getByText('MARKER_HOME_PAGE')).toBeVisible()
    const notePage = chunkWith('MARKER_NOTE_PAGE')
    const notesLayout = chunkWith('MARKER_NOTES_LAYOUT')
    expect(requested).toContain(chunkWith('MARKER_ROOT_LAYOUT'))
    expect(requested).toContain(chunkWith('MARKER_HOME_PAGE'))
    expect(requested).not.toContain(notePage)
    expect(requested).not.toContain(notesLayout)
    expect(requested).not.toContain(chunkWith('MARKER_NOTES_INDEX'))

    await page.getByText('open note 7').click()
    await expect(page.getByText('MARKER_NOTE_PAGE id=7')).toBeVisible()
    await expect(page.getByText('MARKER_NOTES_LAYOUT')).toBeVisible()
    expect(page.url()).toBe(`${base}/notes/7`)
    expect(requested).toContain(notePage)
    expect(requested).toContain(notesLayout)
    // One's preload (one/src/router/useViteRoutes.tsx, preloadRouteModules) also loads every route
    // whose path is a prefix of the target, so `notes/index.tsx` comes with `/notes/7`.
    expect(errors).toEqual([])
})

test('a direct load of a nested dynamic route renders both layouts and the page with its param', async ({ page }) => {
    const { requested, errors } = watch(page)
    await page.goto(`${base}/notes/7`)
    await expect(page.getByText('MARKER_ROOT_LAYOUT')).toBeVisible()
    await expect(page.getByText('MARKER_NOTES_LAYOUT')).toBeVisible()
    await expect(page.getByText('MARKER_NOTE_PAGE id=7')).toBeVisible()
    expect(requested).not.toContain(chunkWith('MARKER_HOME_PAGE'))
    expect(errors).toEqual([])
})
