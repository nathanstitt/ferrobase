import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test } from '@playwright/test'
import { createUsers, signInOnForm } from './sign-in'
import { testHome } from './test-home'

// `ferrobase build --out <dir>` and then `ferrobase serve --prebuilt <dir>`: the page loads with no console
// error, a hashed asset is immutable and the document is no-cache. (`serve` still reads --app for the schema
// and the server code.)

const root = join(import.meta.dirname, '..')
const binary = join(root, 'target/release/ferrobase')
const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200') + 2
const base = `http://127.0.0.1:${port}`

let server: ChildProcess
let work: string

test.beforeAll(async () => {
    test.setTimeout(300_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-prebuilt-'))
    // As start-server.sh: PATH is one empty directory, so no JS runtime is in reach of the build or the server.
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    const env = { ...testHome(), PATH: emptyPath }
    const example = join(root, 'example')
    const web = join(work, 'web')
    execFileSync(binary, ['build', '--app', example, '--out', web], { env, stdio: 'pipe' })
    createUsers(binary, join(work, 'data'), env, ['alice'])
    // `serve` needs the dev flag until plan Task 19; the page signs in.
    const args = ['serve', '--app', example, '--data', join(work, 'data'), '--port', String(port), '--public-url', `http://localhost:${port}`, '--prebuilt', web]
    server = spawn(binary, args, { env, stdio: ['ignore', 'pipe', 'pipe'] })
    // The log goes to the error message if the server stops before it listens.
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

test('a prebuilt directory loads with no console error, immutable assets and a no-cache document', async ({ page }) => {
    const errors: string[] = []
    const cache: Record<string, string> = {}
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('response', (response) => {
        const path = new URL(response.url()).pathname
        if (response.status() >= 400) errors.push(`${path}: ${response.status()}`)
        cache[path] = response.headers()['cache-control'] ?? ''
    })
    const document = await page.goto(`${base}/`)
    await signInOnForm(page, 'alice')
    expect(document?.headers()['cache-control']).toBe('no-cache')
    expect(document?.headers()['x-content-type-options']).toBe('nosniff')
    await expect(page.getByTestId('notes-count')).toBeVisible()
    const scripts = Object.keys(cache).filter((path) => path.startsWith('/assets/') && path.endsWith('.js'))
    expect(scripts.length).toBeGreaterThan(0)
    for (const path of scripts) expect(cache[path], path).toBe('public, max-age=31536000, immutable')
    expect(errors).toEqual([])
})
