import { spawn, type ChildProcess } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test, type Page } from '@playwright/test'
import { testHome } from './test-home'

// Tailwind v4 with uniwind in the production web build (docs/specs/2026-12-01-build-5a-web-build-design.md,
// section 5 step 5): `ferrobase serve` (the release binary) builds a copy of
// crates/ferrobase-build/tests/fixture-uniwind, a One app whose CSS entry has uniwind's light and dark
// themes and two of its own (ocean, sunset). Its node_modules: the example's, a copy of uniwind (its real
// path must be in the app, so that its `react` and `react-native-web` resolve from the app) and links to
// the fixture's tailwindcss and culori (`pnpm install --frozen-lockfile` in the fixture first).

const root = join(import.meta.dirname, '..')
const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200') + 4
const base = `http://127.0.0.1:${port}`
const fixture = join(root, 'crates/ferrobase-build/tests/fixture-uniwind')

let server: ChildProcess
let work: string

const noModules = (path: string) => basename(path) !== 'node_modules'

test.beforeAll(async () => {
    test.setTimeout(300_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-uniwind-'))
    const app = join(work, 'app')
    cpSync(fixture, app, { recursive: true, filter: noModules })
    const modules = join(app, 'node_modules')
    mkdirSync(modules)
    for (const name of readdirSync(join(root, 'example/node_modules'))) {
        symlinkSync(join(root, 'example/node_modules', name), join(modules, name))
    }
    cpSync(join(fixture, 'node_modules/uniwind'), join(modules, 'uniwind'), { recursive: true, filter: noModules })
    for (const name of ['tailwindcss', 'culori']) symlinkSync(join(fixture, 'node_modules', name), join(modules, name))
    // As start-server.sh: PATH is one empty directory, so no JS runtime is in reach of the server.
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    const args = ['serve', '--app', app, '--data', join(work, 'data'), '--port', String(port), '--public-url', `http://localhost:${port}`]
    server = spawn(join(root, 'target/release/ferrobase'), args, {
        env: { ...testHome(), PATH: emptyPath },
        stdio: ['ignore', 'pipe', 'pipe'],
    })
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
    rmSync(work, { recursive: true, force: true })
})

/** Collects console errors, page errors and failed requests of `page`. */
function watch(page: Page): string[] {
    const problems: string[] = []
    page.on('console', (message) => {
        if (message.type() === 'error') problems.push(message.text())
    })
    page.on('pageerror', (error) => problems.push(error.message))
    page.on('requestfailed', (request) => problems.push(`${request.url()} ${request.failure()?.errorText}`))
    page.on('response', (response) => {
        if (response.status() >= 400) problems.push(`${response.status()} ${response.url()}`)
    })
    return problems
}

// The theme colours of global.css.
const surface = { light: 'rgb(255, 255, 255)', dark: 'rgb(11, 17, 32)', ocean: 'rgb(207, 250, 254)', sunset: 'rgb(255, 237, 213)' }
const inkLight = 'rgb(17, 24, 39)'

test('Tailwind classes apply, and the theme changes at run time through uniwind with no reload', async ({ page }) => {
    const problems = watch(page)
    await page.emulateMedia({ colorScheme: 'light' })
    await page.goto(`${base}/`)
    const box = page.getByTestId('surface')
    const title = page.getByTestId('title')
    await expect(box).toHaveCSS('background-color', surface.light)
    await expect(title).toHaveCSS('color', inkLight)
    await expect(title).toHaveCSS('font-weight', '700')
    // uniwind's CSS functions: hairlineWidth() is 1px.
    await expect(page.getByTestId('functions')).toHaveCSS('border-top-width', '1px')

    // A marker on window: a reload would lose it.
    await page.evaluate(() => ((window as unknown as { marker: number }).marker = 7))
    await page.getByTestId('theme-ocean').click()
    await expect(box).toHaveCSS('background-color', surface.ocean)
    await expect(title).toHaveCSS('text-decoration-line', 'underline')
    await page.getByTestId('theme-sunset').click()
    await expect(box).toHaveCSS('background-color', surface.sunset)
    await expect(title).toHaveCSS('font-style', 'italic')
    // The `dark:` variant applies when the theme is dark.
    await page.getByTestId('theme-dark').click()
    await expect(box).toHaveCSS('background-color', surface.dark)
    await expect(title).not.toHaveCSS('color', inkLight)
    await page.getByTestId('theme-light').click()
    await expect(box).toHaveCSS('background-color', surface.light)
    await expect(title).toHaveCSS('color', inkLight)
    expect(await page.evaluate(() => (window as unknown as { marker?: number }).marker)).toBe(7)

    expect(problems).toEqual([])
})

test('dark mode follows the system setting, md: follows the width and hover: is in the stylesheet', async ({ page }) => {
    const problems = watch(page)
    await page.emulateMedia({ colorScheme: 'dark' })
    await page.setViewportSize({ width: 1024, height: 800 })
    await page.goto(`${base}/`)
    const box = page.getByTestId('surface')
    await expect(box).toHaveCSS('background-color', surface.dark)
    // p-4 is 16px; md:p-8 is 32px from 768px up.
    await expect(box).toHaveCSS('padding-left', '32px')
    await page.setViewportSize({ width: 500, height: 800 })
    await expect(box).toHaveCSS('padding-left', '16px')

    const href = await page.locator('link[rel="stylesheet"]').getAttribute('href')
    expect(href).toMatch(/^\/assets\/app-[0-9a-f]{16}\.css$/)
    const css = await (await page.request.get(`${base}${href}`)).text()
    expect(css).toContain('.hover\\:bg-red-600:hover')
    expect(problems).toEqual([])
})
