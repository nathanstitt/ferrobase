import { spawn, type ChildProcess } from 'node:child_process'
import { cpSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test } from '@playwright/test'
import { testHome } from './test-home'

// Plain CSS, hashed assets and `public/` (docs/specs/2026-12-01-build-5a-web-build-design.md, section 5,
// steps 5 and 6): `ferrobase serve` builds a copy of crates/ferrobase-build/tests/fixture-css. Its
// `_layout` imports a CSS file that imports another and names an image with `url()`; its page imports an
// image; `public/hello.txt` is a plain file.

const root = join(import.meta.dirname, '..')
const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200') + 3
const base = `http://127.0.0.1:${port}`

let server: ChildProcess
let work: string

test.beforeAll(async () => {
    test.setTimeout(300_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-css-'))
    const app = join(work, 'app')
    cpSync(join(root, 'crates/ferrobase-build/tests/fixture-css'), app, { recursive: true })
    symlinkSync(join(root, 'example/node_modules'), join(app, 'node_modules'))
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

test('the imported CSS styles the page, its url() image and the imported image load, and a public file is served', async ({ page }) => {
    const errors: string[] = []
    const failed: string[] = []
    const responses = new Map<string, { status: number; type: string }>()
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('requestfailed', (request) => failed.push(`${request.url()} ${request.failure()?.errorText}`))
    page.on('response', (response) => {
        responses.set(new URL(response.url()).pathname, { status: response.status(), type: response.headers()['content-type'] ?? '' })
    })
    await page.goto(`${base}/`)

    // A rule of `layout.css` and a rule of the file that it imports.
    const box = page.getByTestId('box')
    await expect(box).toHaveCSS('color', 'rgb(1, 2, 3)')
    await expect(box).toHaveCSS('margin-left', '7px')

    // The stylesheet is one hashed file, linked in the head.
    const links = await page.locator('link[rel="stylesheet"]').evaluateAll((nodes) => nodes.map((n) => (n as HTMLLinkElement).getAttribute('href')))
    expect(links).toHaveLength(1)
    expect(links[0]).toMatch(/^\/assets\/app-[0-9a-f]{16}\.css$/)

    // The image of `url()` in the CSS: requested, served as an image.
    const background = await box.evaluate((node) => getComputedStyle(node).backgroundImage)
    const url = /url\("?([^")]+)"?\)/.exec(background)?.[1]
    expect(url).toMatch(/\/assets\/bg-[0-9a-f]{16}\.png$/)
    const backgroundPath = new URL(url!, base).pathname
    expect(responses.get(backgroundPath)).toEqual({ status: 200, type: 'image/png' })

    // The imported image renders.
    const pixel = page.getByTestId('pixel')
    await expect(pixel).toHaveAttribute('src', /^\/assets\/pixel-[0-9a-f]{16}\.png$/)
    await expect.poll(() => pixel.evaluate((img) => (img as HTMLImageElement).naturalWidth)).toBe(1)
    expect(responses.get(await pixel.getAttribute('src').then((s) => s!))).toEqual({ status: 200, type: 'image/png' })

    // The public file is at its root path, as it is.
    const hello = await page.request.get(`${base}/hello.txt`)
    expect(hello.status()).toBe(200)
    expect(await hello.text()).toBe('hello from public\n')

    expect(errors).toEqual([])
    expect(failed).toEqual([])
    for (const [path, { status }] of responses) expect(status, path).toBeLessThan(400)
})
