import { spawn, type ChildProcess } from 'node:child_process'
import { cpSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test } from '@playwright/test'
import { testHome, writeNotesManifest } from './test-home'

// Env values in the production web build (docs/specs/2026-12-01-build-5a-web-build-design.md, section 5,
// step 4): `ferrobase serve` builds a copy of crates/ferrobase-build/tests/fixture-env. Its `.env` has a
// public name and a name that is not public; its `.env.local` has a wrong value for the public name. The
// server's own environment has one more name that is not public. Only the public value from `.env` may
// reach the page.

const root = join(import.meta.dirname, '..')
const port = Number(process.env.FERROBASE_E2E_PORT ?? '4200') + 2
const base = `http://127.0.0.1:${port}`
const SERVER_SECRET = 'abc123xyz-server-environment'

let server: ChildProcess
let work: string

test.beforeAll(async () => {
    test.setTimeout(300_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-env-'))
    const app = join(work, 'app')
    cpSync(join(root, 'crates/ferrobase-build/tests/fixture-env'), app, { recursive: true })
    writeNotesManifest(app)
    symlinkSync(join(root, 'example/node_modules'), join(app, 'node_modules'))
    const emptyPath = mkdtempSync(join(tmpdir(), 'ferrobase-path-'))
    const args = ['serve', '--app', app, '--data', join(work, 'data'), '--port', String(port), '--public-url', `http://localhost:${port}`]
    server = spawn(join(root, 'target/release/ferrobase'), args, {
        env: { ...testHome(), PATH: emptyPath, NOT_PUBLIC: SERVER_SECRET },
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

test('a public value from .env is on the page and any other name is undefined', async ({ page }) => {
    const errors: string[] = []
    page.on('console', (message) => {
        if (message.type() === 'error') errors.push(message.text())
    })
    page.on('pageerror', (error) => errors.push(error.message))
    await page.goto(`${base}/`)
    const greeting = 'hello from env "quoted" </script>'
    await expect(page.getByTestId('process')).toHaveText(`process=${greeting}`)
    await expect(page.getByTestId('meta')).toHaveText(`meta=${greeting}`)
    await expect(page.getByTestId('hidden')).toHaveText('hidden=undefined')
    await expect(page.getByTestId('mode')).toHaveText('mode=production/production')
    expect(errors).toEqual([])

    // No file of the web output holds a value that is not public, or the value of `.env.local`.
    const assets = join(work, 'data/build')
    const files = [join(assets, 'index.html'), ...readdirSync(join(assets, 'assets')).map((name) => join(assets, 'assets', name))]
    for (const file of files) {
        const text = readFileSync(file, 'utf8')
        for (const secret of [SERVER_SECRET, 'abc123notpublic-from-env-file', 'wrong: from .env.local']) {
            expect(text.includes(secret), `${file} holds ${secret}`).toBe(false)
        }
    }
})
