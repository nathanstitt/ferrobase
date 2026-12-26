import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { expect, test } from '@playwright/test'
import { contextList } from './contexts'
import { testHome } from './test-home'

// The screen of the example package `contacts` (plan dav-4, Task 1): the cards of the user, from the index columns. The
// spec has its own server on a data directory that `ferrobase seed --env test` made, as the spec of `calendar` does.
// `FERROBASE_E2E_BIN` names another binary (a local run with no release build in this checkout); CI uses the release
// binary, as the other specs do.

const root = join(import.meta.dirname, '..')
// The server binds port 0, and its ready line gives the address: no port of this spec can clash with another.
let base = ''
const binary = process.env.FERROBASE_E2E_BIN ?? join(root, 'target/release/ferrobase')

let server: ChildProcess
let work: string
const contexts = contextList()

test.afterEach(async ({}, testInfo) => {
    await contexts.closeAll(testInfo)
})

test.beforeAll(async () => {
    test.setTimeout(300_000)
    work = mkdtempSync(join(tmpdir(), 'ferrobase-contacts-'))
    // Below `work`, so that the removal of `work` removes it too.
    const emptyPath = mkdtempSync(join(work, 'path-'))
    // The public URL has no port, as in the Rust tests: a local origin, which the server lets in.
    const publicUrl = 'http://localhost'
    const env = { ...testHome(), PATH: emptyPath, FERROBASE_HTTP_PUBLIC_URL: publicUrl }
    const data = join(work, 'data')
    execFileSync(binary, ['seed', '--data', data, '--app', join(root, 'example'), '--env', 'test', '--json'], { env, stdio: ['ignore', 'pipe', 'pipe'] })
    const args = ['serve', '--app', join(root, 'example'), '--data', data, '--port', '0', '--public-url', publicUrl]
    server = spawn(binary, args, { env, stdio: ['ignore', 'pipe', 'pipe'] })
    let log = ''
    server.stderr!.on('data', (chunk) => (log += chunk))
    base = await new Promise<string>((resolve, reject) => {
        server.once('exit', (code) => reject(new Error(`ferrobase serve exited with ${code}:\n${log}`)))
        createInterface({ input: server.stdout! }).on('line', (line) => {
            if (!line.includes('"event":"ready"')) return
            const ready = JSON.parse(line) as { url?: string }
            if (ready.url === undefined) reject(new Error(`the ready line has no url: ${line}`))
            else resolve(ready.url)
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

test('the contacts screen lists the seeded cards', async ({ browser }) => {
    const page = await (await contexts.newContext(browser)).newPage()
    await page.goto(`${base}/`)
    await page.getByTestId('sign-in-name').fill('ann@example.test')
    await page.getByTestId('sign-in-password').fill('seed-password')
    await page.getByTestId('sign-in-submit').click()
    await expect(page.getByTestId('sign-in')).toHaveCount(0)
    await expect(page.getByTestId('nav-contacts')).toHaveCount(1)

    // Ann reads the four cards of her book `Ann` and the card of her book `Shared`, not the cards of Bob's book `Bob`.
    // The email is the preferred one, in lower case.
    await page.goto(`${base}/contacts`)
    const card = (name: string) => page.getByTestId('contacts-card').filter({ hasText: name })
    await expect(card('Petra Prefer').getByTestId('contacts-card-email')).toHaveText('petra@example.test')
    await expect(card('Petra Prefer').getByTestId('contacts-card-book')).toHaveText('Ann')
    await expect(card('Johnny Appleseed').getByTestId('contacts-card-email')).toHaveText('johnny@example.test')
    await expect(card('Zoë Ångström').getByTestId('contacts-card-book')).toHaveText('Ann')
    await expect(card('Team').getByTestId('contacts-card-book')).toHaveText('Ann')
    await expect(card('Sam Shared').getByTestId('contacts-card-book')).toHaveText('Shared')
    await expect(page.getByTestId('contacts-card')).toHaveCount(5)
    await expect(card('Dana Driver')).toHaveCount(0)
})
