import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test, type Page } from '@playwright/test'
import { testHome } from './test-home'

// The proof app (docs/specs/2026-12-01-build-5a-web-build-design.md, section 9): a generated One app of
// 12 routes (crates/ferrobase-build/tests/support/generate_app.rs), built with the release binary
// (`ferrobase build`) and served with `ferrobase serve --prebuilt`. The generator runs through
// `cargo run --example generate_app`, which links the installed node_modules (no install per app).
// Each test checks that the console has no error and that no request fails.

const root = join(import.meta.dirname, '..')
const binary = join(root, 'target/release/ferrobase')
const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200') + 5
const base = `http://127.0.0.1:${port}`
const GREETING = 'hello from the generated app'
const TAG = 'tag-from-the-build-environment'
// Not public: one in the build environment, one in the server environment, one in the app's `.env`.
const BUILD_SECRET = 'build-secret-abc123'
const SERVER_SECRET = 'server-secret-xyz789'
const ENV_FILE_SECRET = 'private-token-1-value'

type Manifest = { entry: string; files: Record<string, { bytes: number }>; routes: Record<string, string>; styles: string[] }

let server: ChildProcess
let work: string
let web: string
let manifest: Manifest

test.beforeAll(async () => {
    test.setTimeout(600_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-generated-'))
    const app = join(work, 'app')
    web = join(work, 'web')
    // The generator is a cargo example (debug profile: `cargo test` has built its dependencies). CI has no Rust
    // toolchain in this job: FERROBASE_E2E_GENERATE_APP is the example that another job built (a path in the checkout).
    const generator = process.env.FERROBASE_E2E_GENERATE_APP
    if (generator) {
        execFileSync(resolve(root, generator), [app, '12', '1', root], { cwd: root, stdio: 'pipe' })
    } else {
        execFileSync('cargo', ['run', '-q', '-p', 'ferrobase-build', '--example', 'generate_app', '--', app, '12', '1'], {
            cwd: root,
            stdio: 'pipe',
        })
    }
    // As start-server.sh: PATH is one empty directory, so no JS runtime is in reach of the build or the server.
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    const buildEnv = { ...testHome(), PATH: emptyPath, FERROBASE_PUBLIC_BUILD_TAG: TAG, BUILD_SECRET }
    execFileSync(binary, ['build', '--app', app, '--out', web], { env: buildEnv, stdio: 'pipe' })
    manifest = JSON.parse(readFileSync(join(web, 'build.json'), 'utf8'))
    const args = ['serve', '--app', app, '--data', join(work, 'data'), '--port', String(port), '--public-url', `http://localhost:${port}`, '--prebuilt', web]
    server = spawn(binary, args, { env: { ...testHome(), PATH: emptyPath, SERVER_SECRET }, stdio: ['ignore', 'pipe', 'pipe'] })
    let log = ''
    server.stderr!.on('data', (chunk) => (log += chunk))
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
    if (work) rmSync(work, { recursive: true, force: true })
})

/** Records the request paths of `page` and every console error, page error, failed request and 4xx or 5xx response. */
function watch(page: Page) {
    const requested: string[] = []
    const problems: string[] = []
    const responses: { path: string; status: number; type: string; cache: string }[] = []
    page.on('request', (request) => requested.push(new URL(request.url()).pathname))
    page.on('console', (message) => {
        if (message.type() === 'error') problems.push(message.text())
    })
    page.on('pageerror', (error) => problems.push(error.message))
    page.on('requestfailed', (request) => problems.push(`${request.url()}: ${request.failure()?.errorText}`))
    page.on('response', (response) => {
        const path = new URL(response.url()).pathname
        if (response.status() >= 400) problems.push(`${path}: ${response.status()}`)
        const headers = response.headers()
        responses.push({ path, status: response.status(), type: headers['content-type'] ?? '', cache: headers['cache-control'] ?? '' })
    })
    return { requested, problems, responses }
}

/** The path of the chunk of a route key, as a request path. */
const chunkOf = (key: string): string => {
    const file = manifest.routes[key]
    expect(file, `${key} is in build.json`).toBeTruthy()
    return `/${file}`
}

// One's links preload a route on the intent of the mouse (its path towards a link), so only the home
// page's own chunks are loaded before the first click.

// Every route kind: its URL, the texts that show, and the key of its chunk.
const kinds: [string, string[], string][] = [
    ['/', ['MARKER_ROOT_LAYOUT', 'MARKER_HOME_PAGE'], '/index'],
    ['/about', ['MARKER_ABOUT_PAGE'], '/(info)/about'],
    ['/users', ['MARKER_USERS_LAYOUT', 'MARKER_USERS_INDEX'], '/users/index'],
    ['/users/42', ['MARKER_USERS_LAYOUT', 'MARKER_USER_PAGE id=42'], '/users/[id]'],
    ['/users/john.doe', ['MARKER_USERS_LAYOUT', 'MARKER_USER_PAGE id=john.doe'], '/users/[id]'],
    ['/files/a/b/c', ['MARKER_FILES_PAGE rest=a/b/c'], '/files/[...rest]'],
    ['/platform', ['MARKER_PLATFORM_WEB'], '/platform'],
    ['/styled', ['MARKER_STYLED_PAGE'], '/styled'],
    ['/media', ['MARKER_MEDIA_PAGE'], '/media'],
    ['/env', ['process=' + GREETING], '/env'],
    ['/pkg', ['MARKER_PKG_PAGE', 'collection=notes'], '/pkg'],
    ['/docs', ['MARKER_DOCS_LAYOUT', 'MARKER_DOCS_INDEX'], '/docs/index'],
    ['/docs/intro', ['MARKER_DOCS_LAYOUT', 'MARKER_DOC_PAGE slug=intro'], '/docs/[slug]'],
    ['/no/such/page', ['MARKER_NOT_FOUND'], '/+not-found'],
]

for (const [path, texts, key] of kinds) {
    test(`a direct load of ${path} renders its route`, async ({ page }) => {
        const { requested, problems } = watch(page)
        await page.goto(`${base}${path}`)
        for (const text of texts) await expect(page.getByText(text).first()).toBeVisible()
        expect(requested).toContain(chunkOf(key))
        // The browser did not fetch the chunk of an unrelated route.
        const other = key === '/styled' ? '/media' : '/styled'
        expect(requested).not.toContain(chunkOf(other))
        expect(problems).toEqual([])
    })
}

test('every route kind opens by a link with no reload, and its chunk loads only then', async ({ page }) => {
    const { requested, problems } = watch(page)
    await page.goto(`${base}/`)
    await expect(page.getByText('MARKER_HOME_PAGE')).toBeVisible()
    await page.evaluate(() => ((window as unknown as { marker: number }).marker = 7))
    // The marker shows after the chunk of the home route ran, and `load` comes after every file of the document: the
    // requests of the first load are in `requested`; one idle callback after it lets work that the page puts off to an
    // idle time start first. The link prefetch of One is 'intent' when ONE_LINK_PREFETCH is not set (one/src/views/
    // PreloadLinks.tsx; Ferrobase's build sets no such value): it starts only on a move of the pointer, and no pointer
    // has moved yet. Not 'networkidle': that is a quiet time of 500 ms, not an event of the page (Flashwright warns on it).
    await page.waitForLoadState('load')
    await page.evaluate(() => new Promise<void>((resolveIdle) => requestIdleCallback(() => resolveIdle())))
    // On the home page, no other route's chunk has been requested.
    for (const key of ['/users/[id]', '/docs/[slug]', '/styled', '/media', '/files/[...rest]', '/env', '/pkg', '/platform']) {
        expect(requested, key).not.toContain(chunkOf(key))
    }
    const links: [string, string, string, string][] = [
        ['about', '/about', 'MARKER_ABOUT_PAGE', '/(info)/about'],
        ['users', '/users', 'MARKER_USERS_INDEX', '/users/index'],
        ['user 42', '/users/42', 'MARKER_USER_PAGE id=42', '/users/[id]'],
        ['user john.doe', '/users/john.doe', 'MARKER_USER_PAGE id=john.doe', '/users/[id]'],
        ['files', '/files/a/b/c', 'MARKER_FILES_PAGE rest=a/b/c', '/files/[...rest]'],
        ['platform', '/platform', 'MARKER_PLATFORM_WEB', '/platform'],
        ['styled', '/styled', 'MARKER_STYLED_PAGE', '/styled'],
        ['media', '/media', 'MARKER_MEDIA_PAGE', '/media'],
        ['env', '/env', 'process=' + GREETING, '/env'],
        ['pkg', '/pkg', 'MARKER_PKG_PAGE', '/pkg'],
        ['docs', '/docs', 'MARKER_DOCS_INDEX', '/docs/index'],
        ['doc intro', '/docs/intro', 'MARKER_DOC_PAGE slug=intro', '/docs/[slug]'],
        ['home', '/', 'MARKER_HOME_PAGE', '/index'],
    ]
    for (const [name, path, text, key] of links) {
        await page.getByRole('link', { name, exact: true }).click()
        await expect(page.getByText(text).first()).toBeVisible()
        await expect(page, name).toHaveURL(`${base}${path}`)
        expect(requested, name).toContain(chunkOf(key))
        // One's Link opens a href with a file extension (`/users/john.doe`) as a document load (one/src/utils/url.ts,
        // hasFileExtension), so the server must answer it with the app; the marker is set again after it.
        if (path === '/users/john.doe') {
            await page.evaluate(() => ((window as unknown as { marker: number }).marker = 7))
        } else {
            expect(await page.evaluate(() => (window as unknown as { marker?: number }).marker), `${name} reloaded the page`).toBe(7)
        }
    }
    expect(problems).toEqual([])
})

test('a route that no file matches shows the not-found route, by a direct URL and after a client-side navigation', async ({ page }) => {
    const { problems } = watch(page)
    await page.goto(`${base}/nothing/here/at/all`)
    await expect(page.getByText('MARKER_NOT_FOUND')).toBeVisible()
    await page.goto(`${base}/`)
    await expect(page.getByText('MARKER_HOME_PAGE')).toBeVisible()
    await page.evaluate(() => {
        history.pushState({}, '', '/also/missing')
        window.dispatchEvent(new PopStateEvent('popstate'))
    })
    await expect(page.getByText('MARKER_NOT_FOUND')).toBeVisible()
    expect(problems).toEqual([])
})

test('an image from code, and a font and an image from CSS, load with the right type and an immutable cache', async ({ page }) => {
    const { problems, responses } = watch(page)
    await page.goto(`${base}/media`)
    await expect(page.getByTestId('font-text')).toBeVisible()
    await page.evaluate(() => document.fonts.ready)
    const png = responses.filter((r) => r.path.endsWith('.png'))
    const font = responses.filter((r) => r.path.endsWith('.woff2'))
    expect(png.length, 'an image from code and an image from CSS').toBeGreaterThanOrEqual(2)
    expect(font).toHaveLength(1)
    for (const r of png) {
        expect(r.status, r.path).toBe(200)
        expect(r.type, r.path).toBe('image/png')
        expect(r.cache, r.path).toBe('public, max-age=31536000, immutable')
    }
    expect(font[0].status).toBe(200)
    expect(font[0].type).toBe('font/woff2')
    expect(font[0].cache).toBe('public, max-age=31536000, immutable')
    // The browser decoded the image and uses the font; the plain CSS applies.
    expect(await page.getByTestId('pixel').evaluate((img: HTMLImageElement) => img.naturalWidth)).toBeGreaterThan(0)
    expect(await page.evaluate(() => document.fonts.check('16px ProofFont'))).toBe(true)
    await expect(page.getByTestId('font-text')).toHaveCSS('font-family', /ProofFont/)
    await expect(page.getByTestId('plain-box')).toHaveCSS('margin-left', '7px')
    await expect(page.getByTestId('plain-box')).toHaveCSS('background-image', /\/assets\/bg-.*\.png/)
    expect(problems).toEqual([])
})

// The theme colours of global.css.
const surface = { light: 'rgb(255, 255, 255)', dark: 'rgb(11, 15, 25)', ocean: 'rgb(10, 61, 98)', forest: 'rgb(20, 83, 45)' }

test('Tailwind classes apply, and the theme changes at run time with no reload', async ({ page }) => {
    const { problems } = watch(page)
    await page.emulateMedia({ colorScheme: 'light' })
    await page.goto(`${base}/styled`)
    const box = page.getByTestId('surface')
    const title = page.getByTestId('title')
    await expect(box).toHaveCSS('background-color', surface.light)
    await expect(title).toHaveCSS('font-weight', '700')
    await expect(title).toHaveCSS('color', 'rgb(17, 24, 39)')
    await page.evaluate(() => ((window as unknown as { marker: number }).marker = 7))
    await page.getByTestId('theme-ocean').click()
    await expect(box).toHaveCSS('background-color', surface.ocean)
    await expect(title).toHaveCSS('text-decoration-line', 'underline')
    await page.getByTestId('theme-forest').click()
    await expect(box).toHaveCSS('background-color', surface.forest)
    await expect(title).toHaveCSS('font-style', 'italic')
    await page.getByTestId('theme-dark').click()
    await expect(box).toHaveCSS('background-color', surface.dark)
    await page.getByTestId('theme-light').click()
    await expect(box).toHaveCSS('background-color', surface.light)
    expect(await page.evaluate(() => (window as unknown as { marker?: number }).marker)).toBe(7)
    expect(problems).toEqual([])
})

test('dark mode follows the system setting', async ({ page }) => {
    const { problems } = watch(page)
    await page.emulateMedia({ colorScheme: 'dark' })
    await page.goto(`${base}/styled`)
    await expect(page.getByTestId('surface')).toHaveCSS('background-color', surface.dark)
    // `dark:text-yellow-300` wins over `text-ink` (rgb(243, 244, 246) in the dark theme).
    await expect(page.getByTestId('title')).not.toHaveCSS('color', 'rgb(243, 244, 246)')
    await expect(page.getByTestId('title')).not.toHaveCSS('color', 'rgb(17, 24, 39)')
    expect(problems).toEqual([])
})

test('FERROBASE_PUBLIC_ values are in the page; a name that is not public is in no response', async ({ page }) => {
    const { problems } = watch(page)
    await page.goto(`${base}/env`)
    await expect(page.getByTestId('process')).toHaveText(`process=${GREETING}`)
    await expect(page.getByTestId('meta')).toHaveText(`meta=${GREETING}`)
    await expect(page.getByTestId('tag')).toHaveText(`tag=${TAG}`)
    await expect(page.getByTestId('hidden')).toHaveText('hidden=undefined')
    // Every file of the build, and the document, by HTTP: none holds a value that is not public.
    const paths = ['/', '/build.json', ...Object.keys(manifest.files).map((name) => `/${name}`)]
    for (const path of paths) {
        const response = await page.request.get(`${base}${path}`)
        const body = await response.text()
        for (const secret of [BUILD_SECRET, SERVER_SECRET, ENV_FILE_SECRET]) expect(body.includes(secret), `${path} has ${secret}`).toBe(false)
    }
    expect(problems).toEqual([])
})

test('the document is no-cache, hashed files are immutable and a public file is served', async ({ page }) => {
    const { problems, responses } = watch(page)
    const document = await page.goto(`${base}/`)
    expect(document?.headers()['cache-control']).toBe('no-cache')
    await expect(page.getByText('MARKER_HOME_PAGE')).toBeVisible()
    const assets = responses.filter((r) => r.path.startsWith('/assets/') && r.path.endsWith('.js'))
    expect(assets.length).toBeGreaterThan(1)
    for (const r of assets) expect(r.cache, r.path).toBe('public, max-age=31536000, immutable')
    const hello = await page.request.get(`${base}/hello.txt`)
    expect(hello.status()).toBe(200)
    expect(await hello.text()).toBe('hello from public\n')
    expect(problems).toEqual([])
})

test('a file that is not in the build is a 404, not the app', async ({ page }) => {
    const response = await page.request.get(`${base}/assets/missing-0123.js`)
    expect(response.status()).toBe(404)
})
